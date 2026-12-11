#include <openssl/err.h>
#include <openssl/ssl.h>
#include <openssl/x509v3.h>
#include <string.h>

void *saeos_tls_new(int fd, const char *host, int is_ip, const char *ca) {
  SSL_CTX *ctx = SSL_CTX_new(TLS_client_method());
  if (!ctx)
    return NULL;
  SSL_CTX_set_verify(ctx, SSL_VERIFY_PEER, NULL);
  if (!SSL_CTX_set_min_proto_version(ctx, TLS1_2_VERSION) ||
      !SSL_CTX_load_verify_file(ctx, ca)) {
    SSL_CTX_free(ctx);
    return NULL;
  }
  SSL *ssl = SSL_new(ctx);
  SSL_CTX_free(ctx);
  if (!ssl)
    return NULL;
  int ok = is_ip ? X509_VERIFY_PARAM_set1_ip_asc(SSL_get0_param(ssl), host)
                 : SSL_set1_host(ssl, host);
  if (!ok || (!is_ip && !SSL_set_tlsext_host_name(ssl, host)) ||
      !SSL_set_fd(ssl, fd)) {
    SSL_free(ssl);
    return NULL;
  }
  return ssl;
}
static int outcome(SSL *ssl, int result) {
  if (result > 0)
    return result;
  switch (SSL_get_error(ssl, result)) {
  case SSL_ERROR_WANT_READ:
    return -2;
  case SSL_ERROR_WANT_WRITE:
    return -3;
  case SSL_ERROR_ZERO_RETURN:
    return 0;
  default:
    return -1;
  }
}
int saeos_tls_handshake(void *ssl) {
  ERR_clear_error();
  return outcome(ssl, SSL_connect(ssl));
}
int saeos_tls_read(void *ssl, void *data, int len) {
  ERR_clear_error();
  return outcome(ssl, SSL_read(ssl, data, len));
}
int saeos_tls_write(void *ssl, const void *data, int len) {
  ERR_clear_error();
  return outcome(ssl, SSL_write(ssl, data, len));
}
int saeos_tls_shutdown(void *ssl) {
  ERR_clear_error();
  int r = SSL_shutdown(ssl);
  return r >= 0 ? 1 : outcome(ssl, r);
}
void saeos_tls_free(void *ssl) { SSL_free(ssl); }
void saeos_tls_error(char *out, size_t len) {
  unsigned long error = ERR_peek_last_error();
  if (error)
    ERR_error_string_n(error, out, len);
  else if (len) {
    const char *s = "TLS transport failed";
    size_t n = strlen(s);
    if (n >= len)
      n = len - 1;
    memcpy(out, s, n);
    out[n] = 0;
  }
}
