#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static const struct {
    const char *input, *format, *output, *reference;
} files[] = {
    { "boot.asm",          "elf64", "boot.o",            "/reference/boot.o" },
    { "switch.asm",        "elf64", "switch.o",          "/reference/switch.o" },
    { "interrupt.asm",     "elf64", "interrupt.o",       "/reference/interrupt.o" },
    { "switch.asm",        "win64", "switch.obj",        "/reference/switch.obj" },
    { "interrupt.asm",     "win64", "interrupt.obj",     "/reference/interrupt.obj" },
    { "ap_trampoline.asm", "bin",   "ap_trampoline.bin", "/reference/ap_trampoline.bin" },
};

static int run(const char *program, char **arguments)
{
    pid_t child = fork();
    if (child < 0)
        return -1;
    if (child == 0) {
        execv(program, arguments);
        perror(program);
        _exit(127);
    }
    int status;
    while (waitpid(child, &status, 0) < 0) {
        if (errno != EINTR)
            return -1;
    }
    return WIFEXITED(status) ? WEXITSTATUS(status) : -1;
}

static int compare(const char *file, const char *reference, const char *format)
{
    FILE *a = fopen(file, "rb");
    FILE *b = fopen(reference, "rb");
    int equal = 0;
    if (a && b) {
        unsigned char value[1024], expected[1024];
        for (size_t offset = 0;; offset += sizeof value) {
            size_t count = fread(value, 1, sizeof value, a);
            size_t want = fread(expected, 1, sizeof expected, b);
            // NASM includes the current timestamp in bytes 4–7 of COFF.
            // Compare all other bytes while keeping the kernel's flags.
            if (!offset && count >= 8 && want >= 8 && !strcmp(format, "win64")) {
                memset(value + 4, 0, 4);
                memset(expected + 4, 0, 4);
            }
            if (count != want || memcmp(value, expected, count))
                break;
            if (count < sizeof value) {
                equal = count == want && feof(a) && feof(b) && !ferror(a) && !ferror(b);
                break;
            }
        }
    }
    if (a)
        fclose(a);
    if (b)
        fclose(b);
    return equal;
}

static int make(const char *file)
{
    char *arguments[] = {
        "/bin/make", "--jobserver-style=pipe", "-j2", "-rR", "-f", (char *)file, NULL,
    };
    return run(arguments[0], arguments);
}

static int timestamps(struct timespec *stamps)
{
    for (size_t i = 0; i < sizeof files / sizeof files[0]; ++i) {
        struct stat file;
        if (stat(files[i].output, &file))
            return -1;
        stamps[i] = file.st_mtim;
    }
    return 0;
}

static int changed(struct timespec a, struct timespec b)
{
    return a.tv_sec != b.tv_sec || a.tv_nsec != b.tv_nsec;
}

static int append(const char *path, const char *text)
{
    FILE *file = fopen(path, "a");
    if (!file)
        return -1;
    int written = fputs(text, file);
    int closed = fclose(file);
    return written < 0 || closed != 0 ? -1 : 0;
}

static int barrier(const char *self, const char *other)
{
    // This child submake must inherit a second slot from its parent. If it
    // falls back to serial execution, the first recipe times out here.
    int fd = open(self, O_WRONLY | O_CREAT | O_EXCL, (mode_t)0600);
    if (fd < 0 || close(fd))
        return 1;
    const struct timespec tick = { .tv_nsec = 10000000 };
    for (int number = 0; number < 500; ++number) {
        if (access(other, F_OK) == 0)
            return 0;
        nanosleep(&tick, NULL);
    }
    return 2;
}

static int nasm_test(void)
{
    for (size_t i = 0; i < sizeof files / sizeof files[0]; ++i) {
        char *arguments[] = {
            "/bin/nasm", "-f", (char *)files[i].format, "-o",
            (char *)files[i].output, (char *)files[i].input, NULL,
        };
        if (run(arguments[0], arguments) || !compare(files[i].output, files[i].reference, files[i].format)) {
            fprintf(stderr, "NASM output mismatch or failure for %s\n", files[i].output);
            return 1;
        }
    }
    if (append("invalid.asm", "this is not an x86 opcode\n"))
        return 2;
    char *bad[] = { "/bin/nasm", "-f", "bin", "-o", "invalid.bin", "invalid.asm", NULL };
    if (run(bad[0], bad) != 1 || access("invalid.bin", F_OK) != -1)
        return 3;
    puts("saeos NASM: PASS");
    return 0;
}

static int make_test(void)
{
    enum { OUTPUTS = sizeof files / sizeof files[0] };
    struct timespec initial[OUTPUTS], incremental[OUTPUTS];
    if (make("Jobserver.mk"))
        return 1;
    if (make("Assembly.mk") || access("shell.ok", F_OK) || timestamps(initial))
        return 2;
    for (size_t i = 0; i < OUTPUTS; ++i)
        if (!compare(files[i].output, files[i].reference, files[i].format))
            return 3;
    if (make("Assembly.mk") || timestamps(incremental))
        return 4;
    for (size_t i = 0; i < OUTPUTS; ++i)
        if (changed(initial[i], incremental[i]))
            return 5;
    if (append("switch.asm", "\n; incrementally rebuilt by GNU Make\n") ||
        make("Assembly.mk") || timestamps(incremental))
        return 6;
    for (size_t i = 0; i < OUTPUTS; ++i)
        if (changed(initial[i], incremental[i]) != !strcmp(files[i].input, "switch.asm"))
            return 7;
    struct stat source;
    if (stat("switch.asm", &source) || append("switch.asm", "\nthis is not an x86 opcode\n") || make("Assembly.mk") != 2 ||
        make("Assembly.mk") != 2)
        return 8;
    int fd = open("switch.asm", O_WRONLY);
    if (fd < 0 || ftruncate(fd, source.st_size) || close(fd) || make("Assembly.mk"))
        return 9;
    if (!compare("switch.o", "/reference/switch.o", "elf64") ||
        !compare("switch.obj", "/reference/switch.obj", "win64"))
        return 10;
    int status;
    errno = 0;
    if (waitpid(-1, &status, WNOHANG) != -1 || errno != ECHILD)
        return 11;
    puts("saeos parallel Make: PASS");
    return 0;
}

int main(int argc, char **argv)
{
    if (argc == 4 && !strcmp(argv[1], "barrier"))
        return barrier(argv[2], argv[3]);
    if (argc != 2 || chdir("/assembly"))
        return 125;
    if (!strcmp(argv[1], "nasm"))
        return nasm_test();
    if (!strcmp(argv[1], "make"))
        return make_test();
    return 125;
}
