//! Per-header scaffolding for `mkheaders`: include guards, `#include`
//! dependencies, and the small C-only preprocessor fragments that Rust cannot
//! express directly (function-like macros, `PRI*`/`SCN*`, `assert`, `alloca`,
//! `ar.h` archive format constants, and `compiler-builtins` memory functions).

pub struct HeaderTemplate {
    pub guard: Option<&'static str>,
    pub includes: &'static [&'static str],
    pub pre_decls: &'static str,
    pub mid_macros: &'static str,
    pub post_macros: &'static str,
}

pub fn template_for(header: &str) -> HeaderTemplate {
    match header {
        "sys/socket.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_SOCKET_H"),
            includes: &["<stddef.h>", "<stdint.h>", "<sys/types.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "netinet/in.h" => HeaderTemplate {
            guard: Some("_SAEOS_NETINET_IN_H"),
            includes: &["<sys/socket.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "netinet/tcp.h" => HeaderTemplate {
            guard: Some("_SAEOS_NETINET_TCP_H"),
            includes: &[],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "arpa/inet.h" => HeaderTemplate {
            guard: Some("_SAEOS_ARPA_INET_H"),
            includes: &["<netinet/in.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "netdb.h" => HeaderTemplate {
            guard: Some("_SAEOS_NETDB_H"),
            includes: &["<sys/socket.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "#define h_errno (*__h_errno_location())",
        },
        "poll.h" => HeaderTemplate {
            guard: Some("_SAEOS_POLL_H"),
            includes: &["<stddef.h>", "<stdint.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "sys/ioctl.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_IOCTL_H"),
            includes: &["<stddef.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },

        "pthread.h" => HeaderTemplate {
            guard: Some("_SAEOS_PTHREAD_H"),
            includes: &["<stddef.h>", "<stdint.h>", "<time.h>"],
            pre_decls: "",
            mid_macros: "#define PTHREAD_MUTEX_INITIALIZER 0\n#define PTHREAD_COND_INITIALIZER 0\n#define PTHREAD_RWLOCK_INITIALIZER 0\n#define PTHREAD_ONCE_INIT 0",
            post_macros: "",
        },
        "alloca.h" => HeaderTemplate {
            guard: Some("_SAEOS_ALLOCA_H"),
            includes: &[],
            pre_decls: "",
            mid_macros: "#define alloca(size) __builtin_alloca(size)",
            post_macros: "",
        },
        "ar.h" => HeaderTemplate {
            guard: Some("_SAEOS_AR_H"),
            includes: &[],
            pre_decls: "",
            mid_macros: "\
#define ARMAG \"!<arch>\\n\"
#define SARMAG 8
#define ARFMAG \"`\\n\"
struct ar_hdr {
    char ar_name[16];
    char ar_date[12];
    char ar_uid[6];
    char ar_gid[6];
    char ar_mode[8];
    char ar_size[10];
    char ar_fmag[2];
};",
            post_macros: "",
        },
        "assert.h" => HeaderTemplate {
            guard: None,
            includes: &[],
            pre_decls: "\
#ifdef assert
#undef assert
#endif",
            mid_macros: "",
            post_macros: "\
#ifdef NDEBUG
#define assert(expression) ((void)0)
#else
#define assert(expression) ((expression) ? (void)0 : \\
    __saeos_assert_fail(#expression, __FILE__, __LINE__, __func__))
#endif",
        },
        "ctype.h" => HeaderTemplate {
            guard: Some("_SAEOS_CTYPE_H"),
            includes: &[],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "dirent.h" => HeaderTemplate {
            guard: Some("_SAEOS_DIRENT_H"),
            includes: &["<sys/types.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "errno.h" => HeaderTemplate {
            guard: Some("_SAEOS_ERRNO_H"),
            includes: &[],
            pre_decls: "",
            mid_macros: "",
            post_macros: "#define errno (*__errno_location())",
        },
        "fcntl.h" => HeaderTemplate {
            guard: Some("_SAEOS_FCNTL_H"),
            includes: &["<sys/types.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "inttypes.h" => HeaderTemplate {
            guard: Some("_SAEOS_INTTYPES_H"),
            includes: &["<stdint.h>"],
            pre_decls: "",
            mid_macros: "\
#define PRId8 \"d\"
#define PRIi8 \"i\"
#define PRIo8 \"o\"
#define PRIu8 \"u\"
#define PRIx8 \"x\"
#define PRIX8 \"X\"
#define PRId16 \"d\"
#define PRIi16 \"i\"
#define PRIo16 \"o\"
#define PRIu16 \"u\"
#define PRIx16 \"x\"
#define PRIX16 \"X\"
#define PRId32 \"d\"
#define PRIi32 \"i\"
#define PRIo32 \"o\"
#define PRIu32 \"u\"
#define PRIx32 \"x\"
#define PRIX32 \"X\"
#define PRId64 \"ld\"
#define PRIi64 \"li\"
#define PRIo64 \"lo\"
#define PRIu64 \"lu\"
#define PRIx64 \"lx\"
#define PRIX64 \"lX\"
#define PRIdMAX \"ld\"
#define PRIiMAX \"li\"
#define PRIoMAX \"lo\"
#define PRIuMAX \"lu\"
#define PRIxMAX \"lx\"
#define PRIXMAX \"lX\"
#define PRIdPTR \"ld\"
#define PRIiPTR \"li\"
#define PRIoPTR \"lo\"
#define PRIuPTR \"lu\"
#define PRIxPTR \"lx\"
#define PRIXPTR \"lX\"

#define SCNd8 \"hhd\"
#define SCNi8 \"hhi\"
#define SCNo8 \"hho\"
#define SCNu8 \"hhu\"
#define SCNx8 \"hhx\"
#define SCNd16 \"hd\"
#define SCNi16 \"hi\"
#define SCNo16 \"ho\"
#define SCNu16 \"hu\"
#define SCNx16 \"hx\"
#define SCNd32 \"d\"
#define SCNi32 \"i\"
#define SCNo32 \"o\"
#define SCNu32 \"u\"
#define SCNx32 \"x\"
#define SCNd64 \"ld\"
#define SCNi64 \"li\"
#define SCNo64 \"lo\"
#define SCNu64 \"lu\"
#define SCNx64 \"lx\"
#define SCNdMAX \"ld\"
#define SCNiMAX \"li\"
#define SCNoMAX \"lo\"
#define SCNuMAX \"lu\"
#define SCNxMAX \"lx\"
#define SCNdPTR \"ld\"
#define SCNiPTR \"li\"
#define SCNoPTR \"lo\"
#define SCNuPTR \"lu\"
#define SCNxPTR \"lx\"",
            post_macros: "",
        },
        "locale.h" => HeaderTemplate {
            guard: Some("_SAEOS_LOCALE_H"),
            includes: &[],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "pwd.h" => HeaderTemplate {
            guard: Some("_SAEOS_PWD_H"),
            includes: &["<sys/types.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "saeos/abi.h" => HeaderTemplate {
            guard: Some("SAEOS_ABI_H"),
            includes: &[],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "signal.h" => HeaderTemplate {
            guard: Some("_SAEOS_SIGNAL_H"),
            includes: &["<sys/types.h>"],
            pre_decls: "",
            mid_macros: "\
#define SIG_DFL ((__saeos_sighandler_t)0)
#define SIG_IGN ((__saeos_sighandler_t)1)
#define SIG_ERR ((__saeos_sighandler_t)-1)",
            post_macros: "",
        },
        "stdio.h" => HeaderTemplate {
            guard: Some("_SAEOS_STDIO_H"),
            includes: &["<stdarg.h>", "<sys/types.h>", "<unistd.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "stdlib.h" => HeaderTemplate {
            guard: Some("_SAEOS_STDLIB_H"),
            includes: &["<stddef.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "string.h" => HeaderTemplate {
            guard: Some("_SAEOS_STRING_H"),
            includes: &["<stddef.h>"],
            pre_decls: "",
            // Supplied directly by compiler-builtins (`compiler-builtins-mem`).
            mid_macros: "\
void *memcpy(void *restrict, const void *restrict, size_t);
void *memmove(void *, const void *, size_t);
void *memset(void *, int, size_t);
int memcmp(const void *, const void *, size_t);",
            post_macros: "",
        },
        "strings.h" => HeaderTemplate {
            guard: Some("_SAEOS_STRINGS_H"),
            includes: &["<stddef.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "sys/select.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_SELECT_H"),
            includes: &["<signal.h>", "<time.h>", "<sys/time.h>", "<string.h>"],
            pre_decls: "",
            mid_macros: "\
#define FD_ZERO(set) ((void)memset((set), 0, sizeof(fd_set)))
#define FD_SET(fd, set) ((void)((set)->__words[(fd) / 64] |= (1UL << ((fd) % 64))))
#define FD_CLR(fd, set) ((void)((set)->__words[(fd) / 64] &= ~(1UL << ((fd) % 64))))
#define FD_ISSET(fd, set) (!!((set)->__words[(fd) / 64] & (1UL << ((fd) % 64))))",
            post_macros: "",
        },
        "sys/stat.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_STAT_H"),
            includes: &["<time.h>"],
            pre_decls: "",
            mid_macros: "\
#define st_atime st_atim.tv_sec
#define st_mtime st_mtim.tv_sec
#define st_ctime st_ctim.tv_sec
#define S_ISFIFO(m) (((m) & S_IFMT) == S_IFIFO)
#define S_ISCHR(m) (((m) & S_IFMT) == S_IFCHR)
#define S_ISDIR(m) (((m) & S_IFMT) == S_IFDIR)
#define S_ISBLK(m) (((m) & S_IFMT) == S_IFBLK)
#define S_ISREG(m) (((m) & S_IFMT) == S_IFREG)
#define S_ISLNK(m) (((m) & S_IFMT) == S_IFLNK)
#define S_ISSOCK(m) (((m) & S_IFMT) == S_IFSOCK)",
            post_macros: "",
        },
        "sys/time.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_TIME_H"),
            includes: &["<time.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "#include <sys/select.h>",
        },
        "sys/types.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_TYPES_H"),
            includes: &["<stddef.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "sys/wait.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_WAIT_H"),
            includes: &["<sys/types.h>"],
            pre_decls: "",
            mid_macros: "\
#define WEXITSTATUS(status) (((status) >> 8) & 255)
#define WTERMSIG(status) ((status) & 127)
#define WIFEXITED(status) (WTERMSIG(status) == 0)
#define WIFSIGNALED(status) (WTERMSIG(status) != 0 && WTERMSIG(status) != 127)
#define WIFSTOPPED(status) (((status) & 255) == 127)
#define WSTOPSIG(status) WEXITSTATUS(status)
#define WCOREDUMP(status) ((status) & 128)",
            post_macros: "",
        },
        "time.h" => HeaderTemplate {
            guard: Some("_SAEOS_TIME_H"),
            includes: &["<sys/types.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "unistd.h" => HeaderTemplate {
            guard: Some("_SAEOS_UNISTD_H"),
            includes: &["<sys/types.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        other => panic!("missing template for allowed header `{other}`"),
    }
}
