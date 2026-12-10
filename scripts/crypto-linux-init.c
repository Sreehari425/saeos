/* Disposable Linux init: check the AF_ALG subset, without any host policy writes. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/if_alg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static void check(int ok, const char *what) {
    if (!ok) { fprintf(stderr, "Linux ABI FAIL: %s (%s)\n", what, strerror(errno)); exit(1); }
}
static size_t unhex(const char *text, unsigned char *out) {
    size_t len = strlen(text);
    check(len % 2 == 0, "hex length");
    for (size_t i = 0; i < len / 2; ++i) {
        unsigned value;
        check(sscanf(text + i * 2, "%2x", &value) == 1, "hex byte");
        out[i] = value;
    }
    return len / 2;
}
static int parent(const char *type, const char *name, const void *key, size_t keylen) {
    int fd = socket(AF_ALG, SOCK_SEQPACKET, 0);
    check(fd >= 0, "socket");
    struct sockaddr_alg address = { .salg_family = AF_ALG };
    snprintf((char *)address.salg_type, sizeof(address.salg_type), "%s", type);
    snprintf((char *)address.salg_name, sizeof(address.salg_name), "%s", name);
    check(bind(fd, (struct sockaddr *)&address, sizeof(address)) == 0, name);
    if (key) check(setsockopt(fd, SOL_ALG, ALG_SET_KEY, key, keylen) == 0, "key");
    return fd;
}
static void equal_read(int fd, size_t size, const unsigned char *expected) {
    unsigned char out[16384];
    check(size <= sizeof(out), "output size");
    check(read(fd, out, size) == (ssize_t)size, "read length");
    check(memcmp(out, expected, size) == 0, "output bytes");
}
static void hashes(void) {
    FILE *file = fopen("/hashes.tsv", "r");
    check(file != NULL, "hash fixture");
    unsigned count = 0;
    char name[64], value[4][129];
    while (fscanf(file, "%63s %128s %128s %128s %128s", name, value[0], value[1], value[2], value[3]) == 5) {
        unsigned char expected[4][64];
        size_t len = 0;
        for (int i = 0; i < 4; ++i) len = unhex(value[i], expected[i]);
        int p = parent("hash", name, strncmp(name, "hmac", 4) == 0 ? "key" : NULL, 3);
        int fd = accept(p, NULL, NULL);
        check(fd >= 0, "hash accept");
        check(send(fd, "ab", 2, MSG_MORE) == 2 && send(fd, "c", 1, 0) == 1, "stream send");
        unsigned char shortbuf[7];
        struct iovec iov = { shortbuf, sizeof(shortbuf) };
        struct msghdr msg = { .msg_iov = &iov, .msg_iovlen = 1 };
        check(recvmsg(fd, &msg, 0) == 7 && (msg.msg_flags & MSG_TRUNC), "hash truncation");
        check(memcmp(shortbuf, expected[1], 7) == 0, "short hash bytes");
        equal_read(fd, len, expected[0]);
        check(send(fd, "discard", 7, 0) == 7 && send(fd, "replacement", 11, 0) == 11, "replace send");
        equal_read(fd, len, expected[3]);
        check(send(fd, "stream", 6, MSG_MORE) == 6 && send(fd, "", 0, 0) == 0, "empty final send");
        equal_read(fd, len, expected[2]);
        close(fd); close(p);
        ++count;
    }
    check(count == 3, "all hash algorithms executed");
    fclose(file);
    puts("Linux ABI: hash streaming, empty, reuse and truncation PASS");
}
static void aead(void) {
    FILE *file = fopen("/reference.tsv", "r");
    check(file != NULL, "AEAD fixture");
    char *line = NULL; size_t capacity = 0; unsigned count = 0;
    while (getline(&line, &capacity, file) >= 0) {
        if (line[0] == '#') continue;
        char *f[10]; f[0] = line;
        for (int i = 1; i < 10; ++i) {
            char *tab = strchr(f[i - 1], '\t'); check(tab != NULL, "fixture fields");
            *tab = 0; f[i] = tab + 1;
        }
        unsigned char data[6][8192]; size_t len[6];
        for (int i = 0; i < 6; ++i) { check(strlen(f[i + 3]) <= 16384, "fixture bound"); len[i] = unhex(f[i + 3], data[i]); }
        const char *name = strcmp(f[0], "aes") == 0 ? "gcm(aes)" : "rfc7539(chacha20,poly1305)";
        int p = parent("aead", name, data[0], len[0]);
        check(setsockopt(p, SOL_ALG, ALG_SET_AEAD_AUTHSIZE, NULL, 16) == 0, "tag size optlen");
        for (unsigned encrypt = 0; encrypt <= 1; ++encrypt) {
            int fd = accept(p, NULL, NULL); check(fd >= 0, "AEAD accept");
            unsigned char input[16384], expected[16384];
            size_t input_len = len[2], expected_len = len[2];
            memcpy(input, data[2], len[2]); memcpy(expected, data[2], len[2]);
            if (encrypt) {
                memcpy(input + input_len, data[3], len[3]); input_len += len[3];
                memcpy(expected + expected_len, data[4], len[4]); expected_len += len[4];
                memcpy(expected + expected_len, data[5], len[5]); expected_len += len[5];
            } else {
                memcpy(input + input_len, data[4], len[4]); input_len += len[4];
                memcpy(input + input_len, data[5], len[5]); input_len += len[5];
                memcpy(expected + expected_len, data[3], len[3]); expected_len += len[3];
            }
            union { struct cmsghdr align; unsigned char bytes[80]; } controls = {0};
            struct iovec iov = { input, input_len };
            struct msghdr msg = { .msg_iov = &iov, .msg_iovlen = 1, .msg_control = controls.bytes, .msg_controllen = sizeof(controls.bytes) };
            struct cmsghdr *c = CMSG_FIRSTHDR(&msg);
            c->cmsg_level = SOL_ALG; c->cmsg_type = ALG_SET_OP; c->cmsg_len = CMSG_LEN(4);
            memcpy(CMSG_DATA(c), &encrypt, 4);
            c = CMSG_NXTHDR(&msg, c);
            c->cmsg_level = SOL_ALG; c->cmsg_type = ALG_SET_IV; c->cmsg_len = CMSG_LEN(16);
            unsigned ivlen = 12; memcpy(CMSG_DATA(c), &ivlen, 4); memcpy(CMSG_DATA(c) + 4, data[1], 12);
            c = CMSG_NXTHDR(&msg, c);
            c->cmsg_level = SOL_ALG; c->cmsg_type = ALG_SET_AEAD_ASSOCLEN; c->cmsg_len = CMSG_LEN(4);
            unsigned assoclen = len[2]; memcpy(CMSG_DATA(c), &assoclen, 4);
            check(sendmsg(fd, &msg, 0) == (ssize_t)input_len, "AEAD send length");
            equal_read(fd, expected_len, expected);
            if (!encrypt && expected_len) {
                input[input_len - 1] ^= 1;
                check(sendmsg(fd, &msg, 0) == (ssize_t)input_len, "bad-tag send");
                unsigned char rejected[16384];
                errno = 0;
                check(read(fd, rejected, expected_len) == -1 && errno == EBADMSG, "bad-tag EBADMSG");
            }
            close(fd);
        }
        close(p); ++count;
    }
    check(count == 224, "all AEAD reference cases executed");
    free(line); fclose(file);
    puts("Linux ABI: 224 AEAD records, encrypt/decrypt AAD-prefix layout and bad-tag EBADMSG PASS");
}
int main(void) {
    setbuf(stdout, NULL); setbuf(stderr, NULL);
    mkdir("/proc", 0555);
    check(mount("proc", "/proc", "proc", 0, NULL) == 0, "mount proc");
    int fd;
    FILE *modules = fopen("/modules.txt", "r"); check(modules != NULL, "modules list");
    char path[256];
    while (fscanf(modules, "%255s", path) == 1) {
        fd = open(path, O_RDONLY); check(fd >= 0, path);
        struct stat st; check(fstat(fd, &st) == 0, "module size");
        void *data = malloc(st.st_size); check(data != NULL, "module allocation");
        check(read(fd, data, st.st_size) == st.st_size, "module read");
        check(syscall(SYS_init_module, data, st.st_size, "") == 0 || errno == EEXIST, path);
        free(data); close(fd);
    }
    fclose(modules);
    /* af_alg registers its sysctl when the module loads, not before. */
    fd = open("/proc/sys/crypto/af_alg_restrict", O_WRONLY);
    if (fd >= 0) { check(write(fd, "0", 1) == 1, "guest-only policy"); close(fd); }
    hashes(); aead();
    puts("Linux crypto ABI comparison PASS");
    reboot(RB_POWER_OFF);
    return 0;
}
