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
        "sys/un.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_UN_H"),
            includes: &["<sys/socket.h>"],
            pre_decls: "struct sockaddr_un { unsigned short sun_family; char sun_path[108]; };",
            mid_macros: "",
            post_macros: "",
        },
        "sys/uio.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_UIO_H"),
            includes: &["<sys/types.h>"],
            pre_decls: "struct iovec { void *iov_base; size_t iov_len; };",
            mid_macros: "",
            post_macros: "",
        },
        "paths.h" => HeaderTemplate {
            guard: Some("_SAEOS_PATHS_H"),
            includes: &[],
            pre_decls: "",
            mid_macros: "\
#define _PATH_BSHELL \"/bin/sh\"\n\
#define _PATH_CONSOLE \"/dev/console\"\n\
#define _PATH_DEFPATH \"/bin:/sbin\"\n\
#define _PATH_DEV \"/dev/\"\n\
#define _PATH_DEVNULL \"/dev/null\"\n\
#define _PATH_STDPATH \"/bin:/sbin\"\n\
#define _PATH_TMP \"/tmp/\"\n\
#define _PATH_TTY \"/dev/tty\"",
            post_macros: "",
        },
        "sysexits.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYSEXITS_H"),
            includes: &[],
            pre_decls: "",
            mid_macros: "\
#define EX_OK 0\n\
#define EX_USAGE 64\n\
#define EX_DATAERR 65\n\
#define EX_NOINPUT 66\n\
#define EX_NOUSER 67\n\
#define EX_NOHOST 68\n\
#define EX_UNAVAILABLE 69\n\
#define EX_SOFTWARE 70\n\
#define EX_OSERR 71\n\
#define EX_OSFILE 72\n\
#define EX_CANTCREAT 73\n\
#define EX_IOERR 74\n\
#define EX_TEMPFAIL 75\n\
#define EX_PROTOCOL 76\n\
#define EX_NOPERM 77\n\
#define EX_CONFIG 78",
            post_macros: "",
        },
        "err.h" => HeaderTemplate {
            guard: Some("_SAEOS_ERR_H"),
            includes: &["<stdarg.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "syslog.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYSLOG_H"),
            includes: &[],
            pre_decls: "",
            mid_macros: "\
#define LOG_EMERG 0\n\
#define LOG_ALERT 1\n\
#define LOG_CRIT 2\n\
#define LOG_ERR 3\n\
#define LOG_WARNING 4\n\
#define LOG_NOTICE 5\n\
#define LOG_INFO 6\n\
#define LOG_DEBUG 7\n\
#define LOG_KERN (0<<3)\n\
#define LOG_USER (1<<3)\n\
#define LOG_DAEMON (3<<3)\n\
#define LOG_AUTH (4<<3)\n\
#define LOG_AUTHPRIV (10<<3)\n\
#define LOG_PID 0x01\n\
#define LOG_CONS 0x02\n\
#define LOG_NDELAY 0x08\n\
#define LOG_PERROR 0x20",
            post_macros: "",
        },
        "nl_types.h" => HeaderTemplate {
            guard: Some("_SAEOS_NL_TYPES_H"),
            includes: &[],
            pre_decls: "typedef int nl_item;\ntypedef void *nl_catd;\n#define NL_CAT_LOCALE 1\n#define NL_SETD 1",
            mid_macros: "\
static inline nl_catd catopen(const char *name, int flag) { (void)name; (void)flag; return (nl_catd)-1; }\n\
static inline char *catgets(nl_catd cat, int set, int msg, const char *dflt) { (void)cat; (void)set; (void)msg; return (char *)dflt; }\n\
static inline int catclose(nl_catd cat) { (void)cat; return -1; }",
            post_macros: "",
        },
        "glob.h" => HeaderTemplate {
            guard: Some("_SAEOS_GLOB_H"),
            includes: &["<stddef.h>"],
            pre_decls: "\
typedef struct {
    size_t gl_pathc;
    char **gl_pathv;
    size_t gl_offs;
} glob_t;
#define GLOB_ERR      (1 << 0)
#define GLOB_MARK     (1 << 1)
#define GLOB_NOSORT   (1 << 2)
#define GLOB_DOOFFS   (1 << 3)
#define GLOB_NOCHECK  (1 << 4)
#define GLOB_APPEND   (1 << 5)
#define GLOB_NOESCAPE (1 << 6)
#define GLOB_NOSPACE  1
#define GLOB_ABORTED  2
#define GLOB_NOMATCH  3",
            mid_macros: "\
static inline int glob(const char *pattern, int flags, int (*errfunc)(const char *, int), glob_t *pglob) {
    (void)pattern; (void)flags; (void)errfunc;
    if (pglob) { pglob->gl_pathc = 0; pglob->gl_pathv = (char **)0; pglob->gl_offs = 0; }
    return GLOB_NOMATCH;
}
static inline void globfree(glob_t *pglob) { (void)pglob; }",
            post_macros: "",
        },
        "langinfo.h" => HeaderTemplate {
            guard: Some("_SAEOS_LANGINFO_H"),
            includes: &["<nl_types.h>"],
            pre_decls: "\
#define CODESET 14
#define D_T_FMT 0x20028
#define D_FMT 0x20029
#define T_FMT 0x2002a
#define T_FMT_AMPM 0x2002b
#define AM_STR 0x20026
#define PM_STR 0x20027
#define DAY_1 0x20007
#define DAY_2 0x20008
#define DAY_3 0x20009
#define DAY_4 0x2000a
#define DAY_5 0x2000b
#define DAY_6 0x2000c
#define DAY_7 0x2000d
#define ABDAY_1 0x20000
#define ABDAY_2 0x20001
#define ABDAY_3 0x20002
#define ABDAY_4 0x20003
#define ABDAY_5 0x20004
#define ABDAY_6 0x20005
#define ABDAY_7 0x20006
#define MON_1 0x2001a
#define MON_2 0x2001b
#define MON_3 0x2001c
#define MON_4 0x2001d
#define MON_5 0x2001e
#define MON_6 0x2001f
#define MON_7 0x20020
#define MON_8 0x20021
#define MON_9 0x20022
#define MON_10 0x20023
#define MON_11 0x20024
#define MON_12 0x20025
#define ABMON_1 0x2000e
#define ABMON_2 0x2000f
#define ABMON_3 0x20010
#define ABMON_4 0x20011
#define ABMON_5 0x20012
#define ABMON_6 0x20013
#define ABMON_7 0x20014
#define ABMON_8 0x20015
#define ABMON_9 0x20016
#define ABMON_10 0x20017
#define ABMON_11 0x20018
#define ABMON_12 0x20019
#define RADIXCHAR 0x10000
#define THOUSEP 0x10001
#define YESEXPR 0x50000
#define NOEXPR 0x50001
#define CRNCYSTR 0x4000f",
            mid_macros: "",
            post_macros: "",
        },
        "elf.h"=>HeaderTemplate{guard:Some("_SAEOS_ELF_H"),includes:&["<stdint.h>"],pre_decls:include_str!("elf.h"),mid_macros:"",post_macros:""},
        "link.h"=>HeaderTemplate{guard:Some("_SAEOS_LINK_H"),includes:&["<stddef.h>","<elf.h>","<dlfcn.h>"],pre_decls:include_str!("link.h"),mid_macros:"",post_macros:""},
        "dlfcn.h" => HeaderTemplate {
            guard: Some("_SAEOS_DLFCN_H"),
            includes: &[],
            pre_decls: "typedef struct { const char *dli_fname; void *dli_fbase; const char *dli_sname; void *dli_saddr; } Dl_info;\n#define RTLD_LAZY 1\n#define RTLD_NOW 2\n#define RTLD_GLOBAL 0x100\n#define RTLD_LOCAL 0",
            mid_macros: "\
typedef long Lmid_t;
#define LM_ID_BASE 0L
#define LM_ID_NEWLM (-1L)
#define RTLD_DL_SYMENT 1
#define RTLD_DL_LINKMAP 2
#define RTLD_DI_LMID 1
#define RTLD_DI_LINKMAP 2
#define RTLD_DI_ORIGIN 6
#define RTLD_DI_TLS_MODID 9
#define RTLD_DI_TLS_DATA 10
#define RTLD_DI_PHDR 11
#define RTLD_DEFAULT ((void *)0)
#define RTLD_NEXT ((void *)-1)
#ifdef __SAEOS_DYNAMIC__
void *dlopen(const char *, int);
void *dlsym(void *, const char *);
void *dlmopen(Lmid_t, const char *, int);
void *dlvsym(void *, const char *, const char *);
int dlclose(void *);
char *dlerror(void);
int dladdr(const void *, Dl_info *);
int dladdr1(const void *, Dl_info *, void **, int);
int dlinfo(void *, int, void *);
#else
static inline void *dlopen(const char *path, int flags) { (void)path; (void)flags; return (void *)0; }\n\
static inline void *dlmopen(Lmid_t n,const char *p,int f) { (void)n;(void)p;(void)f;return (void *)0; }
static inline void *dlvsym(void *h, const char *s, const char *v) { (void)h; (void)s; (void)v; return (void *)0; }
static inline void *dlsym(void *handle, const char *name) { (void)handle; (void)name; return (void *)0; }\n\
static inline int dlclose(void *handle) { (void)handle; return -1; }\n\
static inline char *dlerror(void) { return (char *)\"dynamic loading is not supported\"; }\n\
static inline int dlinfo(void *h,int r,void *p) { (void)h; (void)r; (void)p; return -1; }
static inline int dladdr1(const void *a,Dl_info *i,void **e,int f) { (void)a;(void)i;(void)e;(void)f;return 0; }
static inline int dladdr(const void *addr, Dl_info *info) { (void)addr; (void)info; return 0; }
#endif",
            post_macros: "",
        },
        "limits.h" => HeaderTemplate {
            guard: Some("_SAEOS_LIMITS_H"),
            includes: &[],
            pre_decls: "",
            mid_macros: "#define PATH_MAX 4096\n#define NAME_MAX 255\n#define PIPE_BUF 4096\n#define IOV_MAX 1024\n#define ARG_MAX 131072\n#define _POSIX_ARG_MAX 4096\n#define _POSIX_OPEN_MAX 20\n#define _POSIX_PATH_MAX 256\n#define _POSIX_NAME_MAX 14\n#define LINE_MAX 2048\n#define HOST_NAME_MAX 64\n#define _POSIX_HOST_NAME_MAX 255\n#define NGROUPS_MAX 32\n#if __has_include_next(<limits.h>)\n#include_next <limits.h>\n#endif",
            post_macros: "",
        },
        "sys/param.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_PARAM_H"),
            includes: &["<limits.h>", "<sys/types.h>"],
            pre_decls: "",
            mid_macros: "\
#define MAXPATHLEN PATH_MAX
#define NOFILE 256
#define NBBY 8
#ifndef MIN
#define MIN(a,b) (((a)<(b))?(a):(b))
#endif
#ifndef MAX
#define MAX(a,b) (((a)>(b))?(a):(b))
#endif
#define howmany(x,y) (((x)+((y)-1))/(y))
#define roundup(x,y) ((((x)+((y)-1))/(y))*(y))",
            post_macros: "",
        },
        "sys/utsname.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_UTSNAME_H"),
            includes: &[],
            pre_decls: "struct utsname { char sysname[65]; char nodename[65]; char release[65]; char version[65]; char machine[65]; };",
            mid_macros: "",
            post_macros: "",
        },
        "sys/statvfs.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_STATVFS_H"),
            includes: &[],
            pre_decls: "struct statvfs { unsigned long f_bsize; unsigned long f_frsize; unsigned long f_blocks; unsigned long f_bfree; unsigned long f_bavail; unsigned long f_files; unsigned long f_ffree; unsigned long f_favail; unsigned long f_fsid; unsigned long f_flag; unsigned long f_namemax; };",
            mid_macros: "",
            post_macros: "",
        },
        "sys/vfs.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_VFS_H"),
            includes: &["<stdint.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "sys/resource.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_RESOURCE_H"),
            includes: &["<sys/time.h>"],
            pre_decls: "typedef unsigned long rlim_t;\nstruct rlimit { rlim_t rlim_cur; rlim_t rlim_max; };\n#define RLIMIT_CORE 4\n#define RLIM_INFINITY (~0UL)\n#define RLIMIT_DATA 2\n#define RLIMIT_STACK 3\n#define RLIMIT_RSS 5\n#define RLIMIT_NOFILE 7\n#define RLIMIT_AS 9\n#define RUSAGE_SELF 0\n#define RUSAGE_CHILDREN (-1)",
            mid_macros: "",
            post_macros: "",
        },
        "sched.h" => HeaderTemplate {
            guard: Some("_SAEOS_SCHED_H"),
            includes: &[],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "fenv.h" => HeaderTemplate {
            guard: Some("_SAEOS_FENV_H"),
            includes: &[],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "uchar.h" => HeaderTemplate {
            guard: Some("_SAEOS_UCHAR_H"),
            includes: &["<wchar.h>"],
            pre_decls: "#ifndef __cplusplus\ntypedef uint32_t char32_t;\n#endif",
            mid_macros: "",
            post_macros: "",
        },
        "wchar.h" => HeaderTemplate {
            guard: Some("_SAEOS_WCHAR_H"),
            includes: &["<stdint.h>", "<stddef.h>", "<stdio.h>", "<time.h>"],
            pre_decls: "",
            mid_macros: "typedef __WINT_TYPE__ wint_t;\n#define WEOF ((wint_t)-1)",
            post_macros: "",
        },
        "wctype.h" => HeaderTemplate {
            guard: Some("_SAEOS_WCTYPE_H"),
            includes: &[],
            pre_decls: "typedef __WINT_TYPE__ wint_t;\ntypedef unsigned int wctype_t;",
            mid_macros: "",
            post_macros: "",
        },
        "sys/mman.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_MMAN_H"),
            includes: &["<stddef.h>", "<sys/types.h>"],
            pre_decls: "",
            mid_macros: "#define MAP_FAILED ((void *)-1)\n#define MAP_FIXED 0x10\n#define MS_ASYNC 1\n#define MS_INVALIDATE 2\n#define MS_SYNC 4\n#define MADV_NORMAL 0\n#define MADV_RANDOM 1\n#define MADV_SEQUENTIAL 2\n#define MADV_WILLNEED 3\n#define MADV_DONTNEED 4\n#define MFD_CLOEXEC 1U\n#define MFD_ALLOW_SEALING 2U",
            post_macros: "",
        },
        "sys/epoll.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_EPOLL_H"),
            includes: &["<stdint.h>", "<signal.h>"],
            pre_decls: "\
typedef union epoll_data {\n\
    void *ptr;\n\
    int fd;\n\
    uint32_t u32;\n\
    uint64_t u64;\n\
} epoll_data_t;\n\
struct epoll_event {\n\
    uint32_t events;\n\
    epoll_data_t data;\n\
} __attribute__((__packed__));",
            mid_macros: "\
#define EPOLL_CLOEXEC 02000000\n\
#define EPOLL_CTL_ADD 1\n\
#define EPOLL_CTL_DEL 2\n\
#define EPOLL_CTL_MOD 3\n\
#define EPOLLIN 0x001U\n\
#define EPOLLPRI 0x002U\n\
#define EPOLLOUT 0x004U\n\
#define EPOLLERR 0x008U\n\
#define EPOLLHUP 0x010U\n\
#define EPOLLRDHUP 0x2000U\n\
#define EPOLLONESHOT (1U << 30)\n\
#define EPOLLET (1U << 31)",
            post_macros: "",
        },
        "sys/timerfd.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_TIMERFD_H"),
            includes: &["<time.h>"],
            pre_decls: "",
            mid_macros: "\
#define TFD_NONBLOCK 04000\n\
#define TFD_CLOEXEC 02000000\n\
#define TFD_TIMER_ABSTIME 1",
            post_macros: "",
        },
        "sys/eventfd.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_EVENTFD_H"),
            includes: &["<stdint.h>"],
            pre_decls: "typedef uint64_t eventfd_t;",
            mid_macros: "\
#define EFD_SEMAPHORE 1\n\
#define EFD_NONBLOCK 04000\n\
#define EFD_CLOEXEC 02000000",
            post_macros: "",
        },
        "sys/signalfd.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_SIGNALFD_H"),
            includes: &["<stdint.h>", "<signal.h>"],
            pre_decls: "\
struct signalfd_siginfo {\n\
    uint32_t ssi_signo;\n\
    int32_t ssi_errno;\n\
    int32_t ssi_code;\n\
    uint32_t ssi_pid;\n\
    uint32_t ssi_uid;\n\
    int32_t ssi_fd;\n\
    uint32_t ssi_tid;\n\
    uint32_t ssi_band;\n\
    uint32_t ssi_overrun;\n\
    uint32_t ssi_trapno;\n\
    int32_t ssi_status;\n\
    int32_t ssi_int;\n\
    uint64_t ssi_ptr;\n\
    uint64_t ssi_utime;\n\
    uint64_t ssi_stime;\n\
    uint64_t ssi_addr;\n\
    uint16_t ssi_addr_lsb;\n\
    uint16_t __pad2;\n\
    int32_t ssi_syscall;\n\
    uint64_t ssi_call_addr;\n\
    uint32_t ssi_arch;\n\
    uint8_t __pad[28];\n\
};",
            mid_macros: "\
#define SFD_NONBLOCK 04000\n\
#define SFD_CLOEXEC 02000000",
            post_macros: "",
        },
        "sys/file.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_FILE_H"),
            includes: &[],
            pre_decls: "",
            mid_macros: "\
#define LOCK_SH 1\n\
#define LOCK_EX 2\n\
#define LOCK_NB 4\n\
#define LOCK_UN 8",
            post_macros: "",
        },
        "saeos/display.h" => HeaderTemplate {
            guard: Some("_SAEOS_DISPLAY_H"),
            includes: &["<stdint.h>", "<sys/ioctl.h>"],
            pre_decls: "\
#define SAEOS_DISPLAY_IOCTL(dir, nr, sz) (((unsigned long)(dir) << 30) | ((unsigned long)(sz) << 16) | ((unsigned long)'G' << 8) | (unsigned long)(nr))\n\
#define SAEOS_VT_ACQUIRE SAEOS_DISPLAY_IOCTL(0, 0x30, 0)\n\
#define SAEOS_VT_OPEN_GPU SAEOS_DISPLAY_IOCTL(0, 0x31, 0)\n\
#define SAEOS_GPU_MAX_OUTPUTS 16\n\
#define SAEOS_GPU_ABI_VERSION 1U\n\
#define SAEOS_DISPLAY_ABI_VERSION 1U\n\
#define SAEOS_FORMAT_BGRX8888 1U\n\
#define SAEOS_FORMAT_RGBX8888 2U\n\
#define SAEOS_CAP_MODESET 1U\n\
#define SAEOS_CAP_CONSOLE 2U\n\
#define SAEOS_CAP_VIRGL 4U\n\
#define SAEOS_CAP_FAILED 8U\n\
#define SAEOS_CAP_ASYNC 16U\n\
#define SAEOS_COMMIT_TEST_ONLY 1U\n\
#define SAEOS_GPU_HOST_MODE 0xffffffffU\n\
#define SAEOS_OUTPUT_CONNECTED 1U\n\
#define SAEOS_OUTPUT_ENABLED 2U\n\
#define SAEOS_UPDATE_DAMAGE 1U\n\
#define SAEOS_UPDATE_DISABLE 2U\n\
#define SAEOS_SEAT_EVENT_ACTIVATE 1U\n\
#define SAEOS_SEAT_EVENT_DEACTIVATE 2U\n\
#define SAEOS_SEAT_EVENT_KEY 3U\n\
#define SAEOS_SEAT_EVENT_POINTER 4U\n\
#define SAEOS_SEAT_EVENT_RESET 5U\n\
struct saeos_display_output {\n\
    uint32_t version;\n\
    uint32_t index;\n\
    uint32_t capabilities;\n\
    uint32_t pci;\n\
    uint32_t mode_count;\n\
    uint32_t current_mode;\n\
    uint32_t name_len;\n\
    uint32_t reserved;\n\
    char name[32];\n\
};\n\
struct saeos_display_mode {\n\
    uint32_t id;\n\
    uint32_t width;\n\
    uint32_t height;\n\
    uint32_t stride;\n\
    uint32_t format;\n\
};\n\
struct saeos_display_buffer {\n\
    uint32_t handle;\n\
    uint32_t mode_id;\n\
    uint32_t width;\n\
    uint32_t height;\n\
    uint32_t stride;\n\
    uint32_t format;\n\
    uint64_t size;\n\
    uint64_t offset;\n\
};\n\
struct saeos_gpu_info {\n\
    uint32_t version;\n\
    uint32_t index;\n\
    uint32_t capabilities;\n\
    uint32_t pci;\n\
    uint32_t output_count;\n\
    uint32_t reserved0;\n\
    uint32_t name_len;\n\
    uint32_t reserved1;\n\
    char name[32];\n\
};\n\
struct saeos_gpu_output {\n\
    uint32_t output_id;\n\
    uint32_t reserved;\n\
    struct saeos_display_output info;\n\
};\n\
struct saeos_gpu_mode {\n\
    uint32_t output_id;\n\
    struct saeos_display_mode mode;\n\
};\n\
struct saeos_gpu_allocate {\n\
    uint32_t output_id;\n\
    uint32_t mode_id;\n\
};\n\
struct saeos_gpu_buffer {\n\
    uint32_t output_id;\n\
    uint32_t reserved;\n\
    struct saeos_display_buffer buf;\n\
};\n\
struct saeos_gpu_commit_entry {\n\
    uint32_t output_id;\n\
    uint32_t mode_id;\n\
    uint32_t handle;\n\
    uint32_t reserved;\n\
};\n\
struct saeos_gpu_commit {\n\
    uint32_t flags;\n\
    uint32_t count;\n\
    uint64_t cookie;\n\
    struct saeos_gpu_commit_entry entries[SAEOS_GPU_MAX_OUTPUTS];\n\
};\n\
struct saeos_gpu_event_entry {\n\
    uint32_t output_id;\n\
    uint32_t submitted;\n\
    uint32_t retired;\n\
    uint32_t reserved;\n\
};\n\
struct saeos_gpu_event {\n\
    uint64_t cookie;\n\
    uint32_t count;\n\
    uint32_t reserved;\n\
    struct saeos_gpu_event_entry entries[SAEOS_GPU_MAX_OUTPUTS];\n\
};\n\
struct saeos_gpu_submit_entry {\n\
    uint32_t output_id;\n\
    uint32_t mode_id;\n\
    uint32_t handle;\n\
    uint32_t flags;\n\
    uint32_t x;\n\
    uint32_t y;\n\
    uint32_t width;\n\
    uint32_t height;\n\
};\n\
struct saeos_gpu_submit {\n\
    uint32_t flags;\n\
    uint32_t count;\n\
    uint64_t cookie;\n\
    uint64_t generation;\n\
    struct saeos_gpu_submit_entry entries[SAEOS_GPU_MAX_OUTPUTS];\n\
};\n\
struct saeos_gpu_result {\n\
    uint64_t cookie;\n\
    uint64_t completion_ns;\n\
    uint32_t status;\n\
    uint32_t count;\n\
    struct saeos_gpu_event_entry entries[SAEOS_GPU_MAX_OUTPUTS];\n\
};\n\
struct saeos_gpu_topology_entry {\n\
    uint32_t output_id;\n\
    uint32_t flags;\n\
    uint32_t preferred_width;\n\
    uint32_t preferred_height;\n\
};\n\
struct saeos_gpu_topology {\n\
    uint64_t generation;\n\
    struct saeos_gpu_topology_entry entries[SAEOS_GPU_MAX_OUTPUTS];\n\
};\n\
struct saeos_seat_event {\n\
    uint64_t timestamp_ns;\n\
    uint32_t kind;\n\
    uint32_t a;\n\
    uint32_t b;\n\
    uint32_t c;\n\
};\n\
#define SAEOS_DISPLAY_RELEASE SAEOS_DISPLAY_IOCTL(0, 3, 0)\n\
#define SAEOS_DISPLAY_DESTROY SAEOS_DISPLAY_IOCTL(1, 6, 4)\n\
#define SAEOS_GPU_INFO SAEOS_DISPLAY_IOCTL(2, 0x10, 64)\n\
#define SAEOS_GPU_OUTPUT SAEOS_DISPLAY_IOCTL(3, 0x11, 72)\n\
#define SAEOS_GPU_MODE SAEOS_DISPLAY_IOCTL(3, 0x12, 24)\n\
#define SAEOS_GPU_CLAIM SAEOS_DISPLAY_IOCTL(1, 0x13, 4)\n\
#define SAEOS_GPU_ALLOCATE SAEOS_DISPLAY_IOCTL(1, 0x14, 8)\n\
#define SAEOS_GPU_BUFFER SAEOS_DISPLAY_IOCTL(3, 0x15, 48)\n\
#define SAEOS_GPU_COMMIT SAEOS_DISPLAY_IOCTL(1, 0x16, 272)\n\
#define SAEOS_GPU_SUBMIT SAEOS_DISPLAY_IOCTL(1, 0x17, 536)\n\
#define SAEOS_GPU_RESULT SAEOS_DISPLAY_IOCTL(2, 0x18, 280)\n\
#define SAEOS_GPU_TOPOLOGY SAEOS_DISPLAY_IOCTL(2, 0x19, 264)",
            mid_macros: "",
            post_macros: "",
        },
        "setjmp.h" => HeaderTemplate {
            guard: Some("_SAEOS_SETJMP_H"),
            includes: &[],
            pre_decls: "typedef unsigned long jmp_buf[9];",
            mid_macros: "int setjmp(unsigned long *) __attribute__((__returns_twice__));\nint _setjmp(unsigned long *) __attribute__((__returns_twice__));",
            post_macros: "",
        },
        "math.h" => HeaderTemplate {
            guard: Some("_SAEOS_MATH_H"),
            includes: &[],
            pre_decls: "",
            mid_macros: "\
#define M_PI 3.14159265358979323846\n#define M_LN2 0.69314718055994530942\n#define M_SQRT2 1.41421356237309504880\n#define HUGE_VAL (__builtin_huge_val())\n\
#define HUGE_VALF (__builtin_huge_valf())\n\
#define INFINITY (__builtin_inff())\n\
#define NAN (__builtin_nanf(\"\"))\n\
#define FP_NAN 0\n\
#define FP_INFINITE 1\n\
#define FP_NORMAL 2\n\
#define FP_SUBNORMAL 3\n\
#define FP_ZERO 4\n\
#define FP_ILOGB0 (-__INT_MAX__ - 1)\n\
#define FP_ILOGBNAN __INT_MAX__\n\
#ifndef __cplusplus\n\
#define isnan(x) __builtin_isnan(x)\n\
#define isinf(x) __builtin_isinf(x)\n\
#define isfinite(x) __builtin_isfinite(x)\n\
#define isnormal(x) __builtin_isnormal(x)\n\
#define signbit(x) __builtin_signbit(x)\n\
#define fpclassify(x) __builtin_fpclassify(FP_NAN, FP_INFINITE, FP_NORMAL, FP_SUBNORMAL, FP_ZERO, x)\n\
#endif",
            post_macros: "",
        },
        "sys/socket.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_SOCKET_H"),
            includes: &["<stddef.h>", "<stdint.h>", "<sys/types.h>", "<sys/uio.h>"],
            pre_decls: "\
struct msghdr {\n\
    void *msg_name;\n\
    unsigned int msg_namelen;\n\
    struct iovec *msg_iov;\n\
    size_t msg_iovlen;\n\
    void *msg_control;\n\
    size_t msg_controllen;\n\
    int msg_flags;\n\
};\n\
struct cmsghdr {\n\
    size_t cmsg_len;\n\
    int cmsg_level;\n\
    int cmsg_type;\n\
};\n\
struct ucred {\n\
    pid_t pid;\n\
    uid_t uid;\n\
    gid_t gid;\n\
};",
            mid_macros: "\
#define AF_LOCAL AF_UNIX\n\
#define PF_UNIX AF_UNIX\n\
#define PF_LOCAL AF_UNIX\n\
#define SO_PEERCRED 17\n\
#define SO_DOMAIN 39\n#define SO_ACCEPTCONN 30\n\
#define SCM_RIGHTS 1\n\
#define MSG_CTRUNC 8\n\
#define MSG_CMSG_CLOEXEC 0x40000000\n\
#define CMSG_ALIGN(len) (((len) + sizeof(size_t) - 1) & ~(sizeof(size_t) - 1))\n\
#define CMSG_SPACE(len) (CMSG_ALIGN(sizeof(struct cmsghdr)) + CMSG_ALIGN(len))\n\
#define CMSG_LEN(len) (CMSG_ALIGN(sizeof(struct cmsghdr)) + (len))\n\
#define CMSG_DATA(cmsg) ((unsigned char *)(cmsg) + CMSG_ALIGN(sizeof(struct cmsghdr)))\n\
#define CMSG_FIRSTHDR(mhdr) ((mhdr)->msg_controllen >= sizeof(struct cmsghdr) ? (struct cmsghdr *)(mhdr)->msg_control : (struct cmsghdr *)0)\n\
#define CMSG_NXTHDR(mhdr, cmsg) (((cmsg) == (struct cmsghdr *)0) ? CMSG_FIRSTHDR(mhdr) : (((unsigned char *)(cmsg) + CMSG_ALIGN((cmsg)->cmsg_len) + sizeof(struct cmsghdr) <= (unsigned char *)(mhdr)->msg_control + (mhdr)->msg_controllen) ? (struct cmsghdr *)((unsigned char *)(cmsg) + CMSG_ALIGN((cmsg)->cmsg_len)) : (struct cmsghdr *)0))",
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
            pre_decls: "\
struct winsize { unsigned short ws_row; unsigned short ws_col; unsigned short ws_xpixel; unsigned short ws_ypixel; };
#define TIOCSCTTY 0x540e
#define TIOCGPGRP 0x540f
#define TIOCSPGRP 0x5410
#define TIOCOUTQ 0x5411
#define TIOCGWINSZ 0x5413
#define TIOCSWINSZ 0x5414
#define FIONREAD 0x541b
#define TIOCINQ FIONREAD
#define TIOCNOTTY 0x5422
#define TIOCGSID 0x5429
#define TIOCGPTLCK 0x80045439U
#define TIOCGPTN 0x80045430U
#define TIOCSPTLCK 0x40045431U
#define VT_GETSTATE 0x5603
#define VT_ACTIVATE 0x5606
#define VT_WAITACTIVE 0x5607",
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
            mid_macros: "#define EDOM 33\n#define EFBIG 27\n#define EWOULDBLOCK EAGAIN\n#define ETIME 62\n#define EPROTO 71",
            post_macros: "#define errno (*__errno_location())",
        },
        "fcntl.h" => HeaderTemplate {
            guard: Some("_SAEOS_FCNTL_H"),
            includes: &["<sys/types.h>"],
            pre_decls: "struct flock { short l_type; short l_whence; off_t l_start; off_t l_len; pid_t l_pid; };\n#define F_RDLCK 0\n#define F_WRLCK 1\n#define F_UNLCK 2\n#define F_GETLK 5\n#define F_SETLK 6\n#define F_SETLKW 7\n#define F_DUPFD_CLOEXEC 1030\n#define F_ADD_SEALS 1033\n#define F_GET_SEALS 1034\n#define F_SEAL_SEAL 0x0001\n#define F_SEAL_SHRINK 0x0002\n#define F_SEAL_GROW 0x0004\n#define F_SEAL_WRITE 0x0008\n#define AT_FDCWD (-100)\n#define AT_SYMLINK_NOFOLLOW 0x100\n#define AT_REMOVEDIR 0x200\n#define AT_EACCESS 0x200\n#define AT_SYMLINK_FOLLOW 0x400\n#define AT_EMPTY_PATH 0x1000\n#define O_NOCTTY 0400\n#define O_DSYNC 010000\n#define O_NOFOLLOW 0400000\n#define O_SYNC 04010000",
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
        "grp.h" => HeaderTemplate {
            guard: Some("_SAEOS_GRP_H"),
            includes: &["<sys/types.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "sys/sysmacros.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_SYSMACROS_H"),
            includes: &["<sys/types.h>"],
            pre_decls: "",
            mid_macros: "\
#define major(dev) ((unsigned int)(((dev) >> 8) & 0xfff))
#define minor(dev) ((unsigned int)(((dev) & 0xff) | (((dev) >> 12) & 0xfff00)))
#define makedev(maj, min) ((dev_t)((((unsigned long)(min)) & 0xff) | ((((unsigned long)(maj)) & 0xfff) << 8) | ((((unsigned long)(min)) & ~0xffUL) << 12)))",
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
#define _NSIG 65
#define NSIG _NSIG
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
        "stdio_ext.h" => HeaderTemplate {
            guard: Some("_SAEOS_STDIO_EXT_H"),
            includes: &["<stdio.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "stdlib.h" => HeaderTemplate {
            guard: Some("_SAEOS_STDLIB_H"),
            includes: &["<stddef.h>"],
            pre_decls: "",
            mid_macros: "#define MB_CUR_MAX (__saeos_mb_cur_max())\nlong double strtold(const char *, char **);",
            post_macros: "",
        },
        "string.h" => HeaderTemplate {
            guard: Some("_SAEOS_STRING_H"),
            includes: &["<stddef.h>"],
            pre_decls: "",
            // Supplied directly by compiler-builtins (`compiler-builtins-mem`).
            mid_macros: "\
void *memcpy(void *__restrict, const void *__restrict, size_t);
void *memmove(void *, const void *, size_t);
void *memset(void *, int, size_t);
int memcmp(const void *, const void *, size_t);",
            post_macros: "",
        },
        "strings.h" => HeaderTemplate {
            guard: Some("_SAEOS_STRINGS_H"),
            includes: &["<stddef.h>"],
            pre_decls: "int bcmp(const void *, const void *, size_t);",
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
#define UTIME_NOW ((1L << 30) - 1L)
#define UTIME_OMIT ((1L << 30) - 2L)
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
        "sys/auxv.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_AUXV_H"),
            includes: &[],
            pre_decls: "",
            mid_macros: "\
#define AT_NULL 0
#define AT_PHDR 3
#define AT_PHENT 4
#define AT_PHNUM 5
#define AT_PAGESZ 6
#define AT_BASE 7
#define AT_ENTRY 9
#define AT_SECURE 23
#define AT_RANDOM 25
#define AT_EXECFN 31
#define AT_SYSINFO_EHDR 33",
            post_macros: "",
        },
        "sys/time.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_TIME_H"),
            includes: &["<time.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "#include <sys/select.h>\n#define timersub(a,b,r) do { (r)->tv_sec=(a)->tv_sec-(b)->tv_sec; (r)->tv_usec=(a)->tv_usec-(b)->tv_usec; if ((r)->tv_usec<0) { (r)->tv_usec+=1000000; --(r)->tv_sec; } } while (0)\n#define timercmp(a,b,op) ((a)->tv_sec == (b)->tv_sec ? (a)->tv_usec op (b)->tv_usec : (a)->tv_sec op (b)->tv_sec)",
        },
        "sys/types.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_TYPES_H"),
            includes: &["<stddef.h>"],
            pre_decls: "typedef unsigned char u_char;\ntypedef unsigned short u_short;\ntypedef unsigned int u_int;\ntypedef unsigned long u_long;",
            mid_macros: "",
            post_macros: "",
        },
        "sys/wait.h" => HeaderTemplate {
            guard: Some("_SAEOS_SYS_WAIT_H"),
            includes: &["<sys/types.h>"],
            pre_decls: "struct rusage;",
            mid_macros: "\
#define WEXITSTATUS(status) (((status) >> 8) & 255)
#define WTERMSIG(status) ((status) & 127)
#define WIFEXITED(status) (WTERMSIG(status) == 0)
#define WIFSIGNALED(status) (WTERMSIG(status) != 0 && WTERMSIG(status) != 127)
#define WIFCONTINUED(status) ((status) == 0xffff)
#define WIFSTOPPED(status) (((status) & 255) == 127)
#define WSTOPSIG(status) WEXITSTATUS(status)
#define WCOREDUMP(status) ((status) & 128)",
            post_macros: "",
        },
        "termios.h" => HeaderTemplate {
            guard: Some("_SAEOS_TERMIOS_H"),
            includes: &["<stdint.h>", "<sys/types.h>"],
            pre_decls: "\
typedef uint32_t tcflag_t;
typedef uint8_t cc_t;
typedef uint32_t speed_t;
#define NCCS 19",
            mid_macros: "\
#define TCSANOW 0
#define TCSADRAIN 1
#define TCSAFLUSH 2
#define TCIFLUSH 0
#define TCOFLUSH 1
#define TCIOFLUSH 2
#define TCOOFF 0
#define TCOON 1
#define TCIOFF 2
#define TCION 3
#define IGNBRK 0000001
#define BRKINT 0000002
#define IGNPAR 0000004
#define PARMRK 0000010
#define INPCK 0000020
#define ISTRIP 0000040
#define INLCR 0000100
#define IGNCR 0000200
#define ICRNL 0000400
#define IXON 0002000
#define IXANY 0004000
#define IXOFF 0010000
#define IMAXBEL 0020000
#define IUTF8 0040000
#define OPOST 0000001
#define ONLCR 0000004
#define OCRNL 0000010
#define ONOCR 0000020
#define ONLRET 0000040
#define OFILL 0000100
#define OFDEL 0000200
#define TABDLY 0014000
#define TAB0 0000000
#define TAB3 0014000
#define CBAUD 0010017
#define B0 0000000
#define B50 0000001
#define B75 0000002
#define B110 0000003
#define B134 0000004
#define B150 0000005
#define B200 0000006
#define B300 0000007
#define B600 0000010
#define B1200 0000011
#define B1800 0000012
#define B2400 0000013
#define B4800 0000014
#define B9600 0000015
#define B19200 0000016
#define B38400 0000017
#define B57600 0010001
#define B115200 0010002
#define B230400 0010003
#define B460800 0010004
#define CSIZE 0000060
#define CS5 0000000
#define CS6 0000020
#define CS7 0000040
#define CS8 0000060
#define CSTOPB 0000100
#define CREAD 0000200
#define PARENB 0000400
#define PARODD 0001000
#define HUPCL 0002000
#define CLOCAL 0004000
#define ISIG 0000001
#define ICANON 0000002
#define ECHO 0000010
#define ECHOE 0000020
#define ECHOK 0000040
#define ECHONL 0000100
#define NOFLSH 0000200
#define TOSTOP 0000400
#define IEXTEN 0100000
#define VINTR 0
#define VQUIT 1
#define VERASE 2
#define VKILL 3
#define VEOF 4
#define VTIME 5
#define VMIN 6
#define VSWTC 7
#define VSTART 8
#define VSTOP 9
#define VSUSP 10
#define VEOL 11
#define VREPRINT 12
#define VDISCARD 13
#define VWERASE 14
#define VLNEXT 15
#define VEOL2 16",
            post_macros: "",
        },
        "time.h" => HeaderTemplate {
            guard: Some("_SAEOS_TIME_H"),
            includes: &["<sys/types.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "struct itimerspec { struct timespec it_interval; struct timespec it_value; };",
        },
        "utime.h" => HeaderTemplate {
            guard: Some("_SAEOS_UTIME_H"),
            includes: &["<sys/types.h>"],
            pre_decls: "",
            mid_macros: "",
            post_macros: "",
        },
        "unistd.h" => HeaderTemplate {
            guard: Some("_SAEOS_UNISTD_H"),
            includes: &["<sys/types.h>"],
            pre_decls: "",
            mid_macros: "#define _PC_LINK_MAX 0\n#define _PC_NAME_MAX 3\n#define _PC_PATH_MAX 4",
            post_macros: "",
        },
        other => panic!("missing template for allowed header `{other}`"),
    }
}
