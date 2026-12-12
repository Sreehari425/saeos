#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void fail(const char *context)
{
    perror(context);
    exit(1);
}

static unsigned long long monotonic_ns(void)
{
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now))
        fail("clock_gettime");
    return (unsigned long long)now.tv_sec * 1000000000ULL + (unsigned long long)now.tv_nsec;
}

// A null argv measures fork, _exit and waitpid with no intervening exec.
static void run(char *const argv[], int quiet)
{
    pid_t child = fork();
    if (child < 0)
        fail("fork");
    if (child == 0) {
        if (!argv)
            _exit(0);
        if (quiet) {
            int sink = open("/dev/null", O_WRONLY);
            if (sink < 0 || dup2(sink, STDOUT_FILENO) < 0)
                fail("/dev/null");
            close(sink);
        }
        char *const env[] = {"HOME=/", "PATH=/bin:/usr/bin", "LC_ALL=C", NULL};
        execve(argv[0], argv, env);
        fail(argv[0]);
    }

    int status;
    pid_t waited;
    do {
        waited = waitpid(child, &status, 0);
    } while (waited < 0 && errno == EINTR);
    if (waited < 0)
        fail("waitpid");
    if (!WIFEXITED(status) || WEXITSTATUS(status)) {
        fprintf(stderr, "%s failed (wait status %d)\n", argv ? argv[0] : "_exit", status);
        exit(1);
    }
}

static void measure(const char *name, const char *phase, unsigned count,
                    char *const argv[], int quiet)
{
    unsigned long long start = monotonic_ns();
    for (unsigned i = 0; i < count; ++i)
        run(argv, quiet);
    unsigned long long elapsed = monotonic_ns() - start;
    printf("process-bench %s %s %u %llu\n", name, phase, count, elapsed);
    fflush(stdout);
}

static void sample(const char *name, unsigned count, char *const argv[], int quiet)
{
    measure(name, "cold", 1, argv, quiet);
    measure(name, "warm", count, argv, quiet);
}

int main(int argc, char **argv)
{
    if (argc != 2 || (strcmp(argv[1], "quick") && strcmp(argv[1], "full"))) {
        fprintf(stderr, "usage: %s full|quick\n", argv[0]);
        return 2;
    }

    int quick = !strcmp(argv[1], "quick");
    if (mkdir("/tmp/process-bench", 0755) || chdir("/tmp/process-bench"))
        fail("/tmp/process-bench");
    FILE *source = fopen("tiny.c", "w");
    if (!source || fputs("int main(void) { return 0; }\n", source) < 0 || fclose(source))
        fail("tiny.c");

    char *const true_argv[] = {"/bin/true", NULL};
    char *const clang_argv[] = {"/bin/clang", "--version", NULL};
    char *const compile[] = {"/bin/cc", "-O2", "-c", "tiny.c", "-o", "tiny.o", NULL};
    char *const link[] = {"/bin/cc", "-Wl,--threads=1", "tiny.o", "-o", "tiny", NULL};
    sample("fork-exit-wait", quick ? 10 : 1000, NULL, 0);
    sample("true", quick ? 10 : 1000, true_argv, 0);
    sample("clang-version", quick ? 2 : 100, clang_argv, 1);
    sample("compile", quick ? 2 : 100, compile, 0);
    sample("link", quick ? 2 : 100, link, 0);

    if (!quick) {
        char *script = "/test/bench-build.sh";
        char *const prepare[] = {"/bin/bash", "--noprofile", "--norc", script, "--prepare", NULL};
        char *const configure[] = {"/bin/bash", "--noprofile", "--norc", script, "--configure-only", NULL};
        run(prepare, 0);
        measure("bash-configure", "single", 1, configure, 0);
    }
    puts("process-bench: PASS");
    return 0;
}
