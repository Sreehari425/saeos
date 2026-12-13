/* Guest-only, included by the static native test driver with -DLDSO_BENCH. */
#include <time.h>

static unsigned long long bench_time(void)
{
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts)) exit(13);
    return ts.tv_sec * 1000000000ULL + ts.tv_nsec;
}

static char *audit_env;
static const char *audit_mode = "off";
static int redirecting;

static void bench_launch(const char *script, int eager, int stats)
{
    pid_t pid = fork();
    if (pid < 0) exit(13);
    if (!pid) {
        char *env[] = {"PATH=/bin:/usr/bin", eager ? "LD_BIND_NOW=1" : "LD_BIND_NOW=",
                       stats ? "LD_DEBUG=statistics" : "LD_DEBUG=", audit_env, NULL};
        char *args[] = {"./lua-lazy", "-e", (char *)script, NULL};
        if (!script) {
            char *micro[] = {"./micro", (char *)audit_mode, NULL};
            env[2] = stats ? "LD_BIND_NOT=1" : "LD_BIND_NOT=";
            execve(micro[0], micro, env);
        } else execve(args[0], args, env);
        _exit(126);
    }
    int status;
    pid_t reaped;
    do reaped = waitpid(pid, &status, 0); while (reaped < 0 && errno == EINTR);
    if (reaped != pid || !WIFEXITED(status) || WEXITSTATUS(status)) exit(13);
}

static int compare_samples(const void *a, const void *b)
{
    unsigned long long x = *(const unsigned long long *)a;
    unsigned long long y = *(const unsigned long long *)b;
    return (x > y) - (x < y);
}

static void benchmark_lua(void)
{
    static const struct { const char *name, *script; } jobs[] = {
        {"minimal", "return"},
        {"stdlib", "assert(math.sqrt(81)==9 and string.upper('lua')=='LUA')"},
        {"require", "assert(require('game').simulate)"},
        {"first", "assert(require('game').simulate(100)==101)"},
        {"repeat", "local g=require('game'); for i=1,1000 do assert(g.simulate(100)==100+i) end"},
    };
    for (size_t j = 0; j < sizeof jobs / sizeof jobs[0]; ++j) {
        const char *script = jobs[j].script;
        if (redirecting && j == 3) script = "assert(require('game').simulate(100)==9001)";
        if (redirecting && j == 4)
            script = "local g=require('game'); for i=1,1000 do assert(g.simulate(100)==9001) end";
        unsigned long long samples[2][30];
        for (int i = 0; i < 35; ++i) {
            for (int k = 0; k < 2; ++k) {
                int eager = (i + k) % 2;
                unsigned long long start = bench_time();
                bench_launch(script, eager, 0);
                unsigned long long elapsed = bench_time() - start;
                if (i >= 5) samples[eager][i - 5] = elapsed;
            }
        }
        for (int eager = 0; eager < 2; ++eager) {
            unsigned long long *s = samples[eager];
            qsort(s, 30, sizeof *s, compare_samples);
            printf("ldso-bench %s %s n=30 median_ns=%llu p95_ns=%llu\n",
                   jobs[j].name, eager ? "eager" : "lazy", (s[14] + s[15]) / 2, s[28]);
            fflush(stdout);
            bench_launch(script, eager, 1);
        }
    }
    puts("ldso-bench PASS");
}

#ifdef LDSO_AUDIT_BENCH
static void benchmark_auditors(void)
{
    static const struct { const char *name; char *env; } modes[] = {
        {"off", NULL}, {"noop", "LD_AUDIT=./noop.so"}, {"count", "LD_AUDIT=./count.so"},
        {"two", "LD_AUDIT=./noop.so:./count.so"}, {"redirect", "LD_AUDIT=./redirect.so"},
    };
    for (size_t i = 0; i < sizeof modes / sizeof modes[0]; ++i) {
        audit_mode = modes[i].name;
        audit_env = modes[i].env;
        redirecting = !strcmp(audit_mode, "redirect");
        printf("ldso-audit-mode %s\n", audit_mode);
        fflush(stdout);
        benchmark_lua();
        bench_launch(NULL, 0, 0);
        bench_launch(NULL, 0, 1);
    }
}
#endif
