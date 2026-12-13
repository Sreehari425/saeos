/* Capture only stderr, so loader tracing cannot be confused with app output. */
static char trace[65536];
static int count_trace(const char *needle)
{
    int n = 0;
    for (char *s = trace; (s = strstr(s, needle)); s += strlen(needle)) ++n;
    return n;
}
static void lazy_run(char *mode, char **env, int expected)
{
    int fd = open("/test/binding.log", O_CREAT|O_TRUNC|O_WRONLY, 0600);
    CHECK(fd >= 0);
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (!pid) {
        if (dup2(fd, 2) < 0) _exit(126);
        close(fd);
        execve("/test/lazy", (char *[]){"/test/lazy", mode, NULL}, env);
        _exit(126);
    }
    close(fd);
    int status;
    CHECK(waitpid(pid, &status, 0) == pid);
    fd = open("/test/binding.log", O_RDONLY);
    CHECK(fd >= 0);
    int len = read(fd, trace, sizeof trace - 1);
    CHECK(len >= 0 && len < (int)sizeof trace - 1);
    trace[len] = 0;
    close(fd);
    if (!WIFEXITED(status) || WEXITSTATUS(status) != expected)
        printf("lazy %s status %d log %s\n", mode, status, trace);
    CHECK(WIFEXITED(status) && WEXITSTATUS(status) == expected);
}
static void lazy_checks(void)
{
    lazy_run("abi", (char *[]){"LD_DEBUG=bindings,statistics", NULL}, 0);
    CHECK(count_trace(": race mode=lazy") == 1 && count_trace(": variadic mode=lazy") == 1);
    CHECK(count_trace(": final_call mode=lazy") == 1 && !count_trace("symbols:"));
    CHECK(count_trace("statistics: startup") == 1 && count_trace("statistics: final") == 1);
    CHECK(count_trace("published=0 ") == 1 && count_trace("repeated=0 ") == 2);
    lazy_run("abi", (char *[]){"LD_DEBUG=bindings", "LD_BIND_NOT=1", NULL}, 0);
    CHECK(count_trace(": race mode=repeated") == 8 && count_trace(": variadic mode=repeated") == 2);
    CHECK(!count_trace("statistics:"));
    lazy_run("now", (char *[]){"LD_DEBUG=all", "LD_BIND_NOW=1", "LD_BIND_NOT=1", NULL}, 0);
    CHECK(count_trace(": race mode=eager") == 1 && count_trace("deferred=0 ") == 2);
    CHECK(count_trace("symbols:") && count_trace("libs:") && count_trace("reloc:") && count_trace("files:"));
    lazy_run("relro", (char *[]){NULL}, 0);
    lazy_run("repeat", (char *[]){"LD_BIND_NOT=1", "LD_DEBUG=statistics", NULL}, 0);
    CHECK(count_trace("published=0 ") == 2 && count_trace("repeated=0 ") == 1);
    lazy_run("fail", (char *[]){NULL}, 127);
    CHECK(count_trace("undefined symbol absent_plt") == 1);
    lazy_run("promotion", (char *[]){"LD_DEBUG=unknown:bad bindings,statistics", NULL}, 0);
    CHECK(count_trace("unknown LD_DEBUG") == 1 && count_trace(": tick mode=promotion") == 1);
    CHECK(count_trace(": tick mode=lazy") == 1 && count_trace("promoted=1 ") == 1);
    lazy_run("fail", (char *[]){"LD_DEBUG=help", NULL}, 0);
    CHECK(count_trace("LD_DEBUG categories:") == 1);
    puts("lazy binding and statistics PASS");
}
