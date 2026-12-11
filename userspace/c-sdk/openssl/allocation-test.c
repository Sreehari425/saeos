/* Fail OpenSSL's real allocator callbacks in fresh child processes so once
 * initialization and error-queue allocation are covered, too. */
#include <fcntl.h>
#include <openssl/crypto.h>
#include <openssl/ssl.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

static size_t attempts, fail_at, live;
static int armed, failed;
static void *allocate(size_t size, const char *file, int line) {
  (void)file; (void)line;
  if (armed && attempts++ == fail_at) { failed = 1; return NULL; }
  void *p = malloc(size);
  if (p) live++;
  return p;
}
static void release(void *p, const char *file, int line) {
  (void)file; (void)line;
  if (p) { live--; free(p); }
}
static void *resize(void *p, size_t size, const char *file, int line) {
  if (!p) return allocate(size, file, line);
  if (!size) { release(p, file, line); return NULL; }
  if (armed && attempts++ == fail_at) { failed = 1; return NULL; }
  return realloc(p, size);
}
static int exercise(size_t nth) {
  fail_at = nth;
  int before = open("/test/message", O_RDONLY);
  if (before < 0 || close(before)) return 1;
  if (!CRYPTO_set_mem_functions(allocate, resize, release)) return 2;
  OSSL_LIB_CTX *libctx = OSSL_LIB_CTX_new();
  if (!libctx || !OPENSSL_init_ssl(0, NULL)) return 5;
  armed = 1;
  SSL_CTX *ctx = SSL_CTX_new_ex(libctx, NULL, TLS_client_method());
  SSL *ssl = NULL;
  if (ctx) {
    SSL_CTX_load_verify_file(ctx, "/test/ca.pem");
    ssl = SSL_new(ctx);
    if (ssl) SSL_set1_host(ssl, "saeos.test");
  }
  SSL_free(ssl);
  SSL_CTX_free(ctx);
  OPENSSL_thread_stop_ex(libctx);
  OSSL_LIB_CTX_free(libctx);
  OPENSSL_cleanup();
  if (!failed || live) {
    printf("allocation failure %zu: failed=%d live=%zu attempts=%zu\n", nth, failed, live, attempts);
    return 3;
  }
  int after = open("/test/message", O_RDONLY);
  if (after != before || close(after)) return 4;
  return 0;
}
int main(void) {
  for (size_t i = 0; i < 40; i++) {
    size_t nth = i < 36 ? i : (size_t[]){100, 200, 500, 1000}[i - 36];
    int pid = fork();
    if (pid < 0) return 1;
    if (!pid) exit(exercise(nth));
    int status = 0;
    if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status) || WEXITSTATUS(status)) {
      printf("OpenSSL allocation case %zu failed status %d\n", nth, status);
      return 2;
    }
  }
  puts("openssl: allocator failure cleanup PASS");
  return 0;
}
