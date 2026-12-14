#include <dlfcn.h>
#include <errno.h>
#include <link.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/mman.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CHECK(x)                                                                                   \
    do {                                                                                           \
        if (!(x)) {                                                                                \
            printf("vdso-test FAILED at line %d: %s\n", __LINE__, #x);                             \
            exit(1);                                                                               \
        }                                                                                          \
    } while (0)

static long raw_clock_gettime(int clk_id, struct timespec *tp)
{
    long ret;
    __asm__ volatile("syscall"
                     : "=a"(ret)
                     : "a"(228L), "D"((long)clk_id), "S"(tp)
                     : "rcx", "r11", "memory");
    return ret;
}

static uint64_t ts_ns(const struct timespec *ts)
{
    return (uint64_t)ts->tv_sec * 1000000000ULL + (uint64_t)ts->tv_nsec;
}

static unsigned long expected_ehdr;
static int found_vdso_phdr;

static int phdr_cb(struct dl_phdr_info *info, size_t size, void *data)
{
    (void)size;
    (void)data;
    if (info->dlpi_name && strcmp(info->dlpi_name, "saeos-vdso.so.1") == 0) {
        CHECK(info->dlpi_addr == expected_ehdr);
        CHECK(info->dlpi_phnum >= 2);
        found_vdso_phdr++;
    }
    return 0;
}

int main(void)
{
    /* 1. Verify AT_SYSINFO_EHDR and readable ELF header */
    unsigned long ehdr = getauxval(AT_SYSINFO_EHDR);
    CHECK(ehdr != 0 && (ehdr & 0xfffUL) == 0);
    const unsigned char *magic = (const unsigned char *)ehdr;
    CHECK(magic[0] == 0x7f && magic[1] == 'E' && magic[2] == 'L' && magic[3] == 'F');
    expected_ehdr = ehdr;

    /* 2. Verify dynamic linker introspection: dl_iterate_phdr, dlsym, dlvsym, dladdr */
    CHECK(dl_iterate_phdr(phdr_cb, NULL) == 0);
    CHECK(found_vdso_phdr == 1);

    typedef long (*vdso_cgt_fn)(int, struct timespec *);
    typedef long (*vdso_gtod_fn)(struct timeval *, void *);
    typedef long (*vdso_time_fn)(time_t *);
    typedef long (*vdso_getcpu_fn)(unsigned *, unsigned *, void *);

    vdso_cgt_fn fn_cgt = (vdso_cgt_fn)dlsym(RTLD_DEFAULT, "__vdso_clock_gettime");
    vdso_cgt_fn fn_cgt_v = (vdso_cgt_fn)dlvsym(RTLD_DEFAULT, "__vdso_clock_gettime", "SAEOS_1.0");
    vdso_gtod_fn fn_gtod = (vdso_gtod_fn)dlsym(RTLD_DEFAULT, "__vdso_gettimeofday");
    vdso_time_fn fn_time = (vdso_time_fn)dlsym(RTLD_DEFAULT, "__vdso_time");
    vdso_getcpu_fn fn_getcpu = (vdso_getcpu_fn)dlsym(RTLD_DEFAULT, "__vdso_getcpu");

    CHECK(fn_cgt != NULL && fn_cgt == fn_cgt_v);
    CHECK(fn_gtod != NULL && fn_time != NULL && fn_getcpu != NULL);

    Dl_info dli;
    memset(&dli, 0, sizeof(dli));
    CHECK(dladdr((void *)fn_cgt, &dli) != 0);
    CHECK(dli.dli_fname && strcmp(dli.dli_fname, "saeos-vdso.so.1") == 0);
    CHECK(dli.dli_sname && strcmp(dli.dli_sname, "__vdso_clock_gettime") == 0);
    CHECK(dli.dli_saddr == (void *)fn_cgt);

    /* 3. Alternating monotonicity & agreement between vDSO and raw syscall */
    int clocks[] = {
        CLOCK_MONOTONIC,
        CLOCK_BOOTTIME,
        CLOCK_REALTIME,
        CLOCK_MONOTONIC_COARSE,
        CLOCK_REALTIME_COARSE,
    };
    for (size_t c = 0; c < sizeof(clocks) / sizeof(clocks[0]); c++) {
        int clk = clocks[c];
        struct timespec a, b;
        CHECK(raw_clock_gettime(clk, &a) == 0);
        uint64_t prev = ts_ns(&a);
        for (int i = 0; i < 200; i++) {
            CHECK(fn_cgt(clk, &b) == 0);
            uint64_t v_ns = ts_ns(&b);
            CHECK(v_ns >= prev);
            CHECK(raw_clock_gettime(clk, &a) == 0);
            uint64_t s_ns = ts_ns(&a);
            CHECK(s_ns >= v_ns);
            prev = s_ns;
        }
    }

    /* 4. Syscall fallback paths (CLOCK_PROCESS_CPUTIME_ID, EINVAL, EFAULT) */
    struct timespec cpu_ts;
    CHECK(clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &cpu_ts) == 0);
    errno = 0;
    CHECK(clock_gettime(99, &cpu_ts) == -1 && errno == EINVAL);
    errno = 0;
    CHECK(clock_gettime(CLOCK_MONOTONIC, NULL) == -1 && errno == EFAULT);

    /* 5. gettimeofday, time, getcpu */
    struct timeval tv;
    CHECK(gettimeofday(&tv, NULL) == 0 && tv.tv_sec > 0 && tv.tv_usec >= 0 && tv.tv_usec < 1000000);
    time_t tloc = 0;
    time_t tret = time(&tloc);
    CHECK(tret > 0 && tret == tloc);
    CHECK(tret >= tv.tv_sec && tret - tv.tv_sec <= 2);

    unsigned cpu = 999, node = 999;
    CHECK(getcpu(&cpu, &node) == 0);
    CHECK(cpu < 64 && node == 0);

    /* 6. mprotect enforcement on [vdso] and [vvar] */
    errno = 0;
    CHECK(mprotect((void *)ehdr, 4096, PROT_READ | PROT_WRITE) == -1 && errno == EACCES);
    errno = 0;
    CHECK(mprotect((void *)(ehdr - 4096), 4096, PROT_READ | PROT_WRITE) == -1 && errno == EACCES);
    errno = 0;
    CHECK(mprotect((void *)(ehdr - 4096), 4096, PROT_READ | PROT_EXEC) == -1 && errno == EACCES);

    /* 7. fork() preserves [vvar] and [vdso], and writing [vvar] triggers SIGSEGV */
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        struct timespec child_ts;
        if (clock_gettime(CLOCK_MONOTONIC, &child_ts) != 0)
            _exit(2);
        if (getcpu(&cpu, &node) != 0 || cpu >= 64)
            _exit(3);
        _exit(0);
    }
    int status = 0;
    CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);

    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        volatile uint32_t *vvar_ro = (volatile uint32_t *)(ehdr - 4096);
        *vvar_ro = 0x12345678U;
        _exit(0);
    }
    CHECK(waitpid(pid, &status, 0) == pid && WIFSIGNALED(status) && WTERMSIG(status) == SIGSEGV);

    /* 8. Quick micro-benchmark: vDSO vs raw syscall */
    const int N = 100000;
    struct timespec t0, t1, tmp;
    CHECK(clock_gettime(CLOCK_MONOTONIC, &t0) == 0);
    for (int i = 0; i < N; i++)
        clock_gettime(CLOCK_MONOTONIC, &tmp);
    CHECK(clock_gettime(CLOCK_MONOTONIC, &t1) == 0);
    uint64_t vdso_ns = ts_ns(&t1) - ts_ns(&t0);

    CHECK(raw_clock_gettime(CLOCK_MONOTONIC, &t0) == 0);
    for (int i = 0; i < N; i++)
        raw_clock_gettime(CLOCK_MONOTONIC, &tmp);
    CHECK(raw_clock_gettime(CLOCK_MONOTONIC, &t1) == 0);
    uint64_t sys_ns = ts_ns(&t1) - ts_ns(&t0);

    printf("vdso-test bench (%d calls): vdso=%llu ns/call, syscall=%llu ns/call\n",
           N, (unsigned long long)(vdso_ns / N), (unsigned long long)(sys_ns / N));
    puts("vdso test PASS");
    return 0;
}
