#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static int run(char *const arguments[], const char *output)
{
    pid_t child = fork();
    if (child < 0)
        return -1;
    if (child == 0) {
        if (output) {
            int fd = open(output, O_CREAT | O_TRUNC | O_WRONLY, 0644u);
            if (fd < 0 || dup2(fd, STDOUT_FILENO) < 0)
                _exit(125);
            if (fd != STDOUT_FILENO)
                close(fd);
        }
        execvp(arguments[0], arguments);
        _exit(127);
    }

    int status;
    while (waitpid(child, &status, 0) < 0) {
        if (errno != EINTR)
            return -1;
    }
    return WIFEXITED(status) ? WEXITSTATUS(status) : -1;
}

#define RUN(...) run((char *const[]){__VA_ARGS__, NULL}, NULL)

static int source(const char *path, const char *text)
{
    FILE *file = fopen(path, "w");
    if (!file)
        return -1;
    int failed = fputs(text, file) < 0;
    return fclose(file) != 0 || failed ? -1 : 0;
}

static int static_elf(const char *path)
{
    unsigned char image[64 + 56 * 64];
    FILE *file = fopen(path, "rb");
    if (!file)
        return 0;
    size_t size = fread(image, 1, sizeof image, file);
    fclose(file);
    if (size < 64 || memcmp(image, "\177ELF\2\1", 6) || image[16] != 2 ||
        image[17] != 0 || image[18] != 62 || image[19] != 0)
        return 0;
    unsigned long offset;
    unsigned short entry_size, count;
    memcpy(&offset, image + 32, sizeof offset);
    memcpy(&entry_size, image + 54, sizeof entry_size);
    memcpy(&count, image + 56, sizeof count);
    if (!count || entry_size != 56 || offset > size || count > (size - offset) / 56)
        return 0;
    for (unsigned i = 0; i < count; ++i) {
        unsigned type;
        memcpy(&type, image + offset + i * 56, sizeof type);
        if (type == 2 || type == 3)
            return 0;
    }
    return 1;
}

#ifdef DYNAMIC_LUA
#include "../dynamic-lua.h"
#endif

int main(int argc, char **argv)
{
    if (argc != 2 || mkdir("/tmp/native-test", 0755) || chdir("/tmp/native-test"))
        return 1;
    if (source("answer.c", "int answer(void) { return 42; }\n") ||
        source("main.c", "int answer(void); int main(void) { return answer() != 42; }\n") ||
        RUN("cc", "-static", "-E", "answer.c", "-o", "answer.i") ||
        RUN("cc", "-static", "-c", "answer.i", "-o", "answer.o") ||
        RUN("ar", "rcs", "libanswer.a", "answer.o") ||
        RUN("cc", "-static", "-o", "answer", "main.c", "libanswer.a") ||
        !static_elf("answer") || RUN("./answer"))
        return 2;
    if (source("bad.c", "bad syntax;\n") ||
        RUN("cc", "-c", "bad.c", "-o", "bad.o") != 1 ||
        RUN("cc", "main.c", "-o", "bad") != 1)
        return 3;
    puts("saeos native C toolchain: PASS");

#ifdef DYNAMIC_LUA
    int result = dynamic_lua(argv[1]);
    if (result) return result;
#else
    const char *archive = "lua-5.4.9.tar.gz";
    if (run((char *const[]){"curl", "--cacert", "/test/fixture-ca.pem", argv[1], NULL}, archive) ||
        RUN("sha256sum", "-c", "/usr/share/saeos-dev/lua.sha256") ||
        RUN("tar", "-xzf", (char *)archive) || chdir("lua-5.4.9/src"))
        return 4;
    if (access("lua", F_OK) == 0 || access("luac", F_OK) == 0 || access("liblua.a", F_OK) == 0)
        return 5;
    if (RUN("make", "generic", "CC=cc -static", "AR=ar rcu", "RANLIB=ranlib", "MYCFLAGS=-DLUA_USE_POSIX") ||
        !static_elf("lua") || !static_elf("luac") || access("liblua.a", R_OK))
        return 6;
#endif
    if (RUN("./lua", "/test/lua-check.lua") ||
        source("bytecode.lua", "assert(6 * 7 == 42); print('saeos native Lua bytecode: PASS')\n") ||
        RUN("./luac", "-o", "bytecode.out", "bytecode.lua") ||
        RUN("./lua", "bytecode.out"))
        return 7;
    return 0;
}
