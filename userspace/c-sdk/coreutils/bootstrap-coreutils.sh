#!/bin/bash
# Natively configure and compile dynamically linked GNU Coreutils inside SaeOS.
set -eu

case "$0" in
    /*) script_self="$0" ;;
    */*) script_self="$(cd -- "${0%/*}" && builtin pwd)/${0##*/}" ;;
    *) script_self="$(builtin pwd)/$0" ;;
esac

sdk=/usr/share/saeos-dev/coreutils
gnu_utils_sdk=/usr/share/saeos-dev/gnu-utils
target=x86_64-unknown-saeos
src_name=coreutils-9.7

jobs="${SAEOS_COREUTILS_JOBS:-2}"
configure_only=0
single_binary=0
lazy_bind=0
do_install=0
install_system=0
install_system_only=0
install_prefix=""
build_root=""
with_gnu_utils=0
gnu_utils_only=0
gnu_utils_list="diffutils patch gzip gawk which time bc ed m4 findutils tar cpio"

usage() {
    cat <<'EOF'
Usage: bootstrap-coreutils.sh [OPTIONS]
  --dir DIR                 Build workspace directory (default: ./coreutils-native, or /tmp/coreutils-native if $PWD is read-only)
  --jobs N                  Parallel make jobs (default: 2)
  --single-binary           Build one dynamic coreutils binary with symlinks (--enable-single-binary=symlinks)
  --lazy                    Link utilities with lazy PLT binding (-Wl,-z,lazy)
  --with-gnu-utils          Also natively build Phase 1 GNU utilities (diffutils, patch, gzip, gawk, which, time, bc, ed, m4, findutils, tar, cpio)
  --gnu-utils-only          Build only the Phase 1 GNU utilities (skip GNU Coreutils)
  --gnu-utils LIST          Comma-separated subset of Phase 1 GNU utilities to build (implies --with-gnu-utils)
  --configure-only          Stop after running ./configure
  --install [PREFIX]        Install built utilities to PREFIX (default: <dir>/install)
  --install-system          Build, stage, verify, and replace /bin utilities (auto-elevates via doas if non-root)
  --install-system-only     Root-only (uid=0, gid=0): apply an already-staged <dir>/stage to /bin (requires --dir)
  -h, --help                Show this help
EOF
}

is_root_uid_gid() {
    [[ "${EUID:-1}" -eq 0 ]] || return 1
    local id_out
    id_out="$(/bin/id 2>/dev/null || true)"
    case "$id_out" in
        *"gid=0("*|*"gid=0 "*|*"gid=0") return 0 ;;
        *) return 1 ;;
    esac
}

verify_staged_coreutils() {
    local stage="$1"
    if [[ ! -d "$stage/bin" ]]; then
        printf 'Error: staged bin directory not found: %s/bin\n' "$stage" >&2
        exit 1
    fi

    if [[ -x "$stage/bin/ls" || -L "$stage/bin/ls" ]]; then
        for req in ls true id cp mv chmod rm ln mkdir readlink; do
            if [[ ! -x "$stage/bin/$req" && ! -L "$stage/bin/$req" ]]; then
                printf 'Error: staged utility missing: %s/bin/%s\n' "$stage" "$req" >&2
                exit 1
            fi
        done

        local check_bin="$stage/bin/ls"
        if [[ -f "$stage/bin/coreutils" && ! -L "$stage/bin/coreutils" ]]; then
            check_bin="$stage/bin/coreutils"
        fi
        local ldd_out
        ldd_out="$(/bin/ldd "$check_bin")"
        case "$ldd_out" in
            *"/lib/libc.so.1"*) ;;
            *)
                printf 'Error: %s is not dynamically linked against /lib/libc.so.1\n' "$check_bin" >&2
                printf '%s\n' "$ldd_out" >&2
                exit 1
                ;;
        esac

        "$stage/bin/true"
        "$stage/bin/id" >/dev/null
        local ls_ver
        ls_ver="$("$stage/bin/ls" --version)"
        case "$ls_ver" in
            *"GNU coreutils"*) ;;
            *)
                printf 'Error: staged ls did not report GNU coreutils:\n%s\n' "$ls_ver" >&2
                exit 1
                ;;
        esac
    else
        local found_any=0
        local b
        for b in "$stage/bin"/*; do
            if [[ -f "$b" && -x "$b" && ! -L "$b" ]]; then
                local ldd_out
                ldd_out="$(/bin/ldd "$b")"
                case "$ldd_out" in
                    *"/lib/libc.so.1"*) found_any=1; break ;;
                    *)
                        printf 'Error: %s is not dynamically linked against /lib/libc.so.1\n' "$b" >&2
                        printf '%s\n' "$ldd_out" >&2
                        exit 1
                        ;;
                esac
            fi
        done
        if [[ "$found_any" -eq 0 ]]; then
            printf 'Error: no staged dynamic executables found in %s/bin\n' "$stage" >&2
            exit 1
        fi
    fi
}

apply_system_install() {
    local root="$1"
    local stage="$root/stage"

    if ! is_root_uid_gid; then
        printf 'Error: --install-system-only requires root (uid=0, gid=0).\n' >&2
        printf 'Run via doas or use --install-system.\n' >&2
        exit 1
    fi

    printf '=== Stage-2 System GNU Utilities Replacement (/bin) ===\n'
    printf 'Verifying staged binaries in %s...\n' "$stage"
    verify_staged_coreutils "$stage"

    local s_cp="$stage/bin/cp"; [[ -x "$s_cp" ]] || s_cp="/bin/cp"
    local s_mv="$stage/bin/mv"; [[ -x "$s_mv" ]] || s_mv="/bin/mv"
    local s_chmod="$stage/bin/chmod"; [[ -x "$s_chmod" ]] || s_chmod="/bin/chmod"
    local s_ln="$stage/bin/ln"; [[ -x "$s_ln" ]] || s_ln="/bin/ln"
    local s_rm="$stage/bin/rm"; [[ -x "$s_rm" ]] || s_rm="/bin/rm"
    local s_mkdir="$stage/bin/mkdir"; [[ -x "$s_mkdir" ]] || s_mkdir="/bin/mkdir"
    local s_readlink="$stage/bin/readlink"; [[ -x "$s_readlink" ]] || s_readlink="/bin/readlink"

    atomic_install_entry() {
        local src="$1"
        local dst_dir="$2"
        local name="$3"
        local tmp="$dst_dir/.${name}.saeos-new"
        "$s_rm" -f "$tmp"
        if [[ -L "$src" ]]; then
            local link_target
            link_target="$("$s_readlink" "$src")"
            "$s_ln" -s "$link_target" "$tmp"
        else
            "$s_cp" "$src" "$tmp"
            "$s_chmod" 0755 "$tmp"
        fi
        "$s_mv" -f "$tmp" "$dst_dir/$name"
    }

    if [[ -f "$stage/bin/coreutils" && ! -L "$stage/bin/coreutils" ]]; then
        atomic_install_entry "$stage/bin/coreutils" /bin coreutils
    fi

    local installed=0
    local entry name
    for entry in "$stage/bin"/*; do
        [[ -e "$entry" || -L "$entry" ]] || continue
        name="${entry##*/}"
        if [[ "$name" == coreutils && -f "$entry" && ! -L "$entry" ]]; then
            installed=$((installed + 1))
            continue
        fi
        if [[ -f "$entry" || -L "$entry" ]]; then
            atomic_install_entry "$entry" /bin "$name"
            installed=$((installed + 1))
        fi
    done

    if [[ -f "$stage/usr/libexec/coreutils/libstdbuf.so" ]]; then
        "$s_mkdir" -p /usr/libexec/coreutils
        atomic_install_entry "$stage/usr/libexec/coreutils/libstdbuf.so" /usr/libexec/coreutils libstdbuf.so
    fi

    printf 'Installed %d GNU Coreutils utilities into /bin.\n' "$installed"
    printf '\n=== Live /bin Verification ===\n'
    /bin/ls --version | /bin/head -n 1
    /bin/ldd /bin/ls
    /bin/true
    if [[ -x /bin/stdbuf && -f /usr/libexec/coreutils/libstdbuf.so ]]; then
        /bin/stdbuf -oL /bin/echo 'stdbuf live check: ok'
    fi
    printf 'Stage-2 GNU Coreutils system replacement complete!\n'
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --dir)
            build_root="$2"
            shift 2
            ;;
        --jobs|-j)
            jobs="$2"
            shift 2
            ;;
        --single-binary)
            single_binary=1
            shift
            ;;
        --lazy)
            lazy_bind=1
            shift
            ;;
        --with-gnu-utils)
            with_gnu_utils=1
            shift
            ;;
        --gnu-utils-only)
            gnu_utils_only=1
            with_gnu_utils=1
            shift
            ;;
        --gnu-utils)
            with_gnu_utils=1
            gnu_utils_list="${2//,/ }"
            shift 2
            ;;
        --configure-only)
            configure_only=1
            shift
            ;;
        --install)
            do_install=1
            if [[ $# -ge 2 && "$2" != -* ]]; then
                install_prefix="$2"
                shift 2
            else
                shift
            fi
            ;;
        --install-system)
            install_system=1
            shift
            ;;
        --install-system-only)
            install_system_only=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            printf 'Unknown option: %s\n' "$1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [[ "$install_system_only" -eq 1 ]]; then
    if [[ -z "$build_root" ]]; then
        printf 'Error: --install-system-only requires --dir DIR\n' >&2
        exit 2
    fi
    case "$build_root" in
        /*) ;;
        *) build_root="$(builtin pwd)/$build_root" ;;
    esac
    apply_system_install "$build_root"
    exit 0
fi

if [[ "$install_system" -eq 1 && "$configure_only" -eq 1 ]]; then
    printf 'Error: --install-system cannot be combined with --configure-only\n' >&2
    exit 2
fi

if [[ "$install_system" -eq 1 && "$do_install" -eq 1 ]]; then
    printf 'Error: --install-system cannot be combined with --install\n' >&2
    exit 2
fi

if [[ -z "$build_root" ]]; then
    if [[ "$PWD" == /usr/share/saeos-dev* ]] || [[ ! -w "$PWD" ]]; then
        build_root=/tmp/coreutils-native
    else
        build_root="$PWD/coreutils-native"
    fi
fi

case "$build_root" in
    /*) ;;
    *) build_root="$(builtin pwd)/$build_root" ;;
esac

if [[ -e "$build_root" ]]; then
    printf 'Build directory already exists: %s\n' "$build_root" >&2
    printf 'Remove it or pass --dir DIR to choose a fresh directory.\n' >&2
    exit 1
fi

mkdir -p "$build_root/shims" "$build_root/build"

# Provide minimal POSIX shims used by configure and Makefile before Coreutils exists.
shims="$build_root/shims"
cat > "$shims/basename" <<'SH'
#!/bin/bash
p="${1:-}"
s="${2:-}"
p="${p%/}"
p="${p##*/}"
if [[ -n "$s" && "$p" != "$s" ]]; then p="${p%"$s"}"; fi
printf '%s\n' "${p:-/}"
SH
cat > "$shims/dirname" <<'SH'
#!/bin/bash
p="${1:-.}"
p="${p%/}"
case "$p" in
    */*) p="${p%/*}"; printf '%s\n' "${p:-/}" ;;
    *) printf '.\n' ;;
esac
SH
cat > "$shims/pwd" <<'SH'
#!/bin/bash
builtin pwd "$@"
SH
cat > "$shims/touch" <<'SH'
#!/bin/bash
for f in "$@"; do
    [[ "$f" == -* ]] && continue
    : >> "$f"
done
SH
cat > "$shims/head" <<'SH'
#!/bin/bash
n=10
if [[ "${1:-}" == -n ]]; then n="$2"; shift 2
elif [[ "${1:-}" == -[0-9]* ]]; then n="${1#-}"; shift; fi
exec /usr/libexec/saeos-bash/awk -v n="$n" 'NR <= n { print } NR >= n { exit }' "$@"
SH
cat > "$shims/tail" <<'SH'
#!/bin/bash
n=10
if [[ "${1:-}" == -n ]]; then n="$2"; shift 2
elif [[ "${1:-}" == -[0-9]* ]]; then n="${1#-}"; shift; fi
exec /usr/libexec/saeos-bash/awk -v n="$n" '{ a[NR]=$0 } END { s=NR-n+1; if (s<1) s=1; for (i=s;i<=NR;i++) print a[i] }' "$@"
SH
cat > "$shims/uniq" <<'SH'
#!/bin/bash
exec /usr/libexec/saeos-bash/awk 'NR==1 || $0!=prev { print; prev=$0 }' "$@"
SH
cat > "$shims/wc" <<'SH'
#!/bin/bash
mode=""
if [[ "${1:-}" == -l || "${1:-}" == -w || "${1:-}" == -c ]]; then mode="$1"; shift; fi
exec /usr/libexec/saeos-bash/awk -v m="$mode" '{ l++; w+=NF; c+=length($0)+1 } END { if (m=="-l") print l; else if (m=="-w") print w; else if (m=="-c") print c; else printf "%d %d %d\n", l, w, c }' "$@"
SH
cat > "$shims/tee" <<'SH'
#!/bin/bash
out="${1:-}"
while IFS= read -r line || [[ -n "$line" ]]; do
    printf '%s\n' "$line"
    if [[ -n "$out" ]]; then printf '%s\n' "$line" >> "$out"; fi
done
SH
cat > "$shims/env" <<'SH'
#!/bin/bash
while [[ $# -gt 0 && "$1" == *=* ]]; do export "$1"; shift; done
if [[ $# -eq 0 ]]; then export -p; else exec "$@"; fi
SH
cat > "$shims/uname" <<'SH'
#!/bin/bash
case "${1:-}" in
    -m|-p) printf 'x86_64\n' ;;
    -r) printf '0.1\n' ;;
    -v) printf 'saeos\n' ;;
    -n) printf 'saeos\n' ;;
    -a) printf 'SaeOS saeos 0.1 saeos x86_64\n' ;;
    *) printf 'SaeOS\n' ;;
esac
SH
cat > "$shims/hostname" <<'SH'
#!/bin/bash
printf 'saeos\n'
SH
cat > "$shims/diff" <<'SH'
#!/bin/bash
while [[ $# -gt 0 && "$1" == -* ]]; do shift; done
exec /usr/libexec/saeos-bash/cmp -s "$1" "$2"
SH
cat > "$shims/tr" <<'SH'
#!/bin/bash
del=0
squeeze=0
while [[ $# -gt 0 && "$1" == -* ]]; do
    case "$1" in
        -d) del=1 ;;
        -s) squeeze=1 ;;
        -ds|-sd) del=1; squeeze=1 ;;
        --) shift; break ;;
    esac
    shift
done
s1="${1:-}"
s2="${2:-}"
exec /usr/libexec/saeos-bash/awk -v del="$del" -v sq="$squeeze" -v s1="$s1" -v s2="$s2" '
function expand(s,    out, i, n, c, c2, j, o, a, b) {
    out = ""
    n = length(s)
    for (i = 1; i <= n; i++) {
        c = substr(s, i, 1)
        if (c == "\\" && i < n) {
            i++; c = substr(s, i, 1)
            if (c == "n") c = "\n"
            else if (c == "r") c = "\r"
            else if (c == "t") c = "\t"
            else if (c ~ /[0-7]/) {
                o = c
                while (i < n && length(o) < 3 && substr(s, i + 1, 1) ~ /[0-7]/) {
                    i++; o = o substr(s, i, 1)
                }
                val = 0
                for (j = 1; j <= length(o); j++) val = val * 8 + substr(o, j, 1)
                c = sprintf("%c", val)
            }
        }
        if (i + 2 <= n && substr(s, i + 1, 1) == "-") {
            a = ord[c]; c2 = substr(s, i + 2, 1); b = ord[c2]
            for (j = a; j <= b; j++) out = out sprintf("%c", j)
            i += 2
        } else {
            out = out c
        }
    }
    return out
}
BEGIN {
    for (i = 0; i < 256; i++) ord[sprintf("%c", i)] = i
    e1 = expand(s1)
    e2 = expand(s2)
    n1 = length(e1)
    n2 = length(e2)
    for (i = 1; i <= n1; i++) {
        c = substr(e1, i, 1)
        in1[c] = 1
        if (n2 > 0) map[c] = substr(e2, (i <= n2 ? i : n2), 1)
    }
    sqset = (del && sq) ? e2 : (n2 > 0 ? e2 : e1)
    for (i = 1; i <= length(sqset); i++) insq[substr(sqset, i, 1)] = 1
    RS = "^$"
    ORS = ""
}
{
    out = ""
    prev = ""
    have_prev = 0
    for (i = 1; i <= length($0); i++) {
        c = substr($0, i, 1)
        if (del && (c in in1)) continue
        if (!del && (c in map)) c = map[c]
        if (sq && have_prev && c == prev && (c in insq)) continue
        out = out c
        prev = c
        have_prev = 1
    }
    printf "%s", out
}'
SH
cat > "$shims/ls" <<'SH'
#!/bin/bash
if [[ "${1:-}" == -t || "${1:-}" == -*t* ]]; then
    shift
    # Automake AM_SANITY_CHECK runs: ls -t "$srcdir/configure" conftest.file
    # Print newest-first (conftest.file before configure).
    if [[ $# -eq 2 ]]; then
        if [[ "$2" -nt "$1" || ! "$1" -nt "$2" ]]; then
            printf '%s\n%s\n' "$2" "$1"
        else
            printf '%s\n%s\n' "$1" "$2"
        fi
        exit 0
    fi
    exec /bin/ls "$@"
fi
exec /bin/ls "$@"
SH
cat > "$shims/chmod" <<'SH'
#!/bin/bash
while [[ $# -gt 0 && "$1" == -* && "$1" != -- ]]; do shift; done
mode="${1:-}"
shift || true
case "$mode" in
    +x|u+x) exec /usr/libexec/saeos-bash/chmod "$mode" "$@" ;;
    *+x*|*755|*775|*777|*700) exec /usr/libexec/saeos-bash/chmod +x "$@" ;;
    *) exit 0 ;;
esac
SH
/usr/libexec/saeos-bash/chmod +x "$shims"/*

export PATH="$shims:/usr/libexec/saeos-bash:/bin:/usr/bin"
export LC_ALL=C

ldflags="-Wl,--threads=1"
if [[ "$lazy_bind" -eq 1 ]]; then
    ldflags="$ldflags -Wl,-z,lazy"
fi
if [[ "${EUID:-1}" -eq 0 ]]; then
    export FORCE_UNSAFE_CONFIGURE=1
fi

build_native_exec_wrapper() {
    local out_bin="$1"
    local dst_name="$2"
    local target_path="$3"
    local flag="$4"
    local cfile="$build_root/gnu-utils/wrap-${dst_name}.c"
    cat > "$cfile" <<EOF
#include <stdlib.h>
#include <unistd.h>
int main(int argc, char **argv) {
    char **nargv = calloc((size_t)argc + 2, sizeof(char *));
    if (!nargv) return 127;
    nargv[0] = argv[0];
    nargv[1] = "$flag";
    for (int i = 1; i < argc; i++) nargv[i + 1] = argv[i];
    nargv[argc + 1] = NULL;
    execv("$target_path", nargv);
    return 127;
}
EOF
    cc -O2 $ldflags "$cfile" -o "$out_bin/$dst_name"
    chmod +x "$out_bin/$dst_name"
}

build_phase1_gnu_utils() {
    local out_bin="$1"
    mkdir -p "$out_bin" "$build_root/gnu-utils"

    if [[ ! -f "$gnu_utils_sdk/gnu-utils-sources.sha256" ]]; then
        printf 'Error: Phase 1 GNU sources not found in %s\n' "$gnu_utils_sdk" >&2
        exit 1
    fi

    printf '\n=== SaeOS Self-Hosted Dynamic Phase 1 GNU Utilities ===\n'
    printf 'Packages: %s\n' "$gnu_utils_list"
    printf 'Output:   %s\n' "$out_bin"

    local p1_make_args=(
        SHELL=/bin/bash
        INFO_DEPS=
        man1_MANS=
        man_MANS=
        ACLOCAL=true
        AUTOCONF=true
        AUTOHEADER=true
        AUTOMAKE=true
        HELP2MAN=true
        MAKEINFO=true
    )

    local pkg
    for pkg in $gnu_utils_list; do
        local tar_name="${pkg}-source.tar.gz"
        if [[ ! -f "$gnu_utils_sdk/$tar_name" ]]; then
            printf 'Error: unknown or missing Phase 1 package archive: %s\n' "$tar_name" >&2
            exit 1
        fi
        printf '\n--- Building %s natively ---\n' "$pkg"
        (cd "$gnu_utils_sdk" && grep " ${tar_name}\$" gnu-utils-sources.sha256 | sha256sum -c -)

        local pdir="$build_root/gnu-utils/$pkg"
        mkdir -p "$pdir/extract" "$pdir/build"
        tar -xzf "$gnu_utils_sdk/$tar_name" -C "$pdir/extract"
        local psrc=""
        local cand
        for cand in "$pdir/extract"/*; do
            if [[ -d "$cand" ]]; then
                psrc="$cand"
                break
            fi
        done

        # Refresh generated files so guest tar mtimes don't trigger autotools.
        sleep 1
        local gen
        for gen in aclocal.m4 configure Makefile.in config.hin config.h.in lib/config.hin bc/libmath.h; do
            if [[ -f "$psrc/$gen" ]]; then
                cp "$psrc/$gen" "$psrc/$gen.tmp" && mv "$psrc/$gen.tmp" "$psrc/$gen"
            fi
        done

        local p1_cfg_env=(
            CONFIG_SHELL=/bin/bash
            CC=cc
            AR=ar
            RANLIB=ranlib
            LD=/bin/ld.lld
            CFLAGS="-O2 -std=gnu17"
            LDFLAGS="$ldflags"
            HELP2MAN=true
            MAKEINFO=true
            ac_cv_prog_cc_c23=no
            ac_cv_func_fork_works=yes
            ac_cv_func_vfork_works=no
            ac_cv_func_getpgrp_void=yes
            ac_cv_func_malloc_0_nonnull=yes
            ac_cv_func_realloc_0_nonnull=yes
            ac_cv_func_calloc_0_nonnull=yes
            gl_cv_func_mbrtowc_incomplete_state=yes
            gl_cv_func_mbrtowc_sanitycheck=yes
            gl_cv_func_getcwd_path_max=yes
            gl_cv_func_getcwd_null=yes
            gl_cv_func_getcwd_posix_signature=yes
            gl_cv_func_nanosleep=yes
            gl_cv_func_sleep_works=yes
            gl_cv_func_working_mktime=yes
            gl_cv_func_strcasecmp_works=yes
            fu_cv_sys_mounted_fread=no
            ac_list_mounted_fs=no
            FORCE_UNSAFE_CONFIGURE=1
        )

        case "$pkg" in
            diffutils)
                (
                    cd "$pdir/build"
                    env "${p1_cfg_env[@]}" /bin/bash "$psrc/configure" \
                        --build="$target" --host="$target" --prefix=/usr --bindir=/bin \
                        --disable-nls --disable-threads
                    sed -i 's/\(S\["REPLACE_MBSTATE_T"\]=\)"1"/\1"0"/' config.status && ./config.status
                    [[ "$configure_only" -eq 1 ]] && exit 0
                    make "${p1_make_args[@]}" -j "$jobs" -C lib all
                    make "${p1_make_args[@]}" -j "$jobs" -C src diff cmp diff3 sdiff
                )
                if [[ "$configure_only" -eq 0 ]]; then
                    cp "$pdir/build/src/diff" "$pdir/build/src/cmp" "$pdir/build/src/diff3" "$pdir/build/src/sdiff" "$out_bin/"
                fi
                ;;
            patch)
                (
                    cd "$pdir/build"
                    env "${p1_cfg_env[@]}" /bin/bash "$psrc/configure" \
                        --build="$target" --host="$target" --prefix=/usr --bindir=/bin \
                        --disable-xattr --disable-threads
                    sed -i 's/\(S\["REPLACE_MBSTATE_T"\]=\)"1"/\1"0"/' config.status && ./config.status
                    [[ "$configure_only" -eq 1 ]] && exit 0
                    make "${p1_make_args[@]}" -j "$jobs" -C lib all
                    make "${p1_make_args[@]}" -j "$jobs" -C src patch
                )
                [[ "$configure_only" -eq 0 ]] && cp "$pdir/build/src/patch" "$out_bin/patch"
                ;;
            gzip)
                (
                    cd "$pdir/build"
                    env "${p1_cfg_env[@]}" /bin/bash "$psrc/configure" \
                        --build="$target" --host="$target" --prefix=/usr --bindir=/bin
                    sed -i 's/\(S\["REPLACE_MBSTATE_T"\]=\)"1"/\1"0"/' config.status && ./config.status
                    [[ "$configure_only" -eq 1 ]] && exit 0
                    make "${p1_make_args[@]}" -j "$jobs" -C lib all
                    make "${p1_make_args[@]}" version.h
                    make "${p1_make_args[@]}" -j "$jobs" gzip
                )
                if [[ "$configure_only" -eq 0 ]]; then
                    cp "$pdir/build/gzip" "$out_bin/gzip"
                    build_native_exec_wrapper "$out_bin" gunzip /bin/gzip -d
                    build_native_exec_wrapper "$out_bin" zcat /bin/gzip -dc
                fi
                ;;
            gawk)
                (
                    cd "$pdir/build"
                    env "${p1_cfg_env[@]}" /bin/bash "$psrc/configure" \
                        --build="$target" --host="$target" --prefix=/usr --bindir=/bin \
                        --disable-nls --disable-mpfr --disable-extensions --without-readline --disable-pma
                    [[ "$configure_only" -eq 1 ]] && exit 0
                    make "${p1_make_args[@]}" -j "$jobs" SUBDIRS="support" all
                    make "${p1_make_args[@]}" -j "$jobs" gawk
                )
                if [[ "$configure_only" -eq 0 ]]; then
                    cp "$pdir/build/gawk" "$out_bin/gawk"
                    cp "$pdir/build/gawk" "$out_bin/awk"
                fi
                ;;
            which)
                (
                    cd "$pdir/build"
                    env "${p1_cfg_env[@]}" /bin/bash "$psrc/configure" \
                        --build="$target" --host="$target" --prefix=/usr --bindir=/bin
                    [[ "$configure_only" -eq 1 ]] && exit 0
                    make "${p1_make_args[@]}" -j "$jobs" which
                )
                [[ "$configure_only" -eq 0 ]] && cp "$pdir/build/which" "$out_bin/which"
                ;;
            time)
                (
                    cd "$pdir/build"
                    env "${p1_cfg_env[@]}" /bin/bash "$psrc/configure" \
                        --build="$target" --host="$target" --prefix=/usr --bindir=/bin
                    [[ "$configure_only" -eq 1 ]] && exit 0
                    make "${p1_make_args[@]}" -j "$jobs" all
                )
                [[ "$configure_only" -eq 0 ]] && cp "$pdir/build/src/time" "$out_bin/time"
                ;;
            bc)
                (
                    cd "$pdir/build"
                    env "${p1_cfg_env[@]}" /bin/bash "$psrc/configure" \
                        --build="$target" --host="$target" --prefix=/usr --bindir=/bin \
                        --without-readline --without-libedit
                    [[ "$configure_only" -eq 1 ]] && exit 0
                    make "${p1_make_args[@]}" -j "$jobs" -C lib all
                    make "${p1_make_args[@]}" -j "$jobs" -C bc -o "$psrc/bc/libmath.h" bc
                    make "${p1_make_args[@]}" -j "$jobs" -C dc dc
                )
                if [[ "$configure_only" -eq 0 ]]; then
                    cp "$pdir/build/bc/bc" "$out_bin/bc"
                    cp "$pdir/build/dc/dc" "$out_bin/dc"
                fi
                ;;
            ed)
                local du_lib="$build_root/gnu-utils/diffutils/build/lib/libdiffutils.a"
                local du_inc="$build_root/gnu-utils/diffutils/extract"
                if [[ ! -f "$du_lib" ]]; then
                    printf 'Note: ed requires diffutils gnulib regex; include diffutils before ed.\n' >&2
                    exit 1
                fi
                local du_regex=""
                for cand in "$du_inc"/*/lib/regex.h; do
                    [[ -f "$cand" ]] && du_regex="$cand" && break
                done
                mkdir -p "$pdir/inc"
                {
                    printf '#define _REGEX_INCLUDE_LIMITS_H 1\n'
                    printf '#define _REGEX_LARGE_OFFSETS 1\n'
                    printf '#define regcomp rpl_regcomp\n'
                    printf '#define regexec rpl_regexec\n'
                    printf '#define regerror rpl_regerror\n'
                    printf '#define regfree rpl_regfree\n'
                    cat "$du_regex"
                } > "$pdir/inc/regex.h"
                (
                    cd "$pdir/build"
                    /bin/bash "$psrc/configure" --prefix=/usr --bindir=/bin \
                        CC=cc CPPFLAGS="-I$pdir/inc" CFLAGS="-O2 -std=gnu17" LDFLAGS="$ldflags"
                    [[ "$configure_only" -eq 1 ]] && exit 0
                    make -j "$jobs" buffer.o carg_parser.o global.o io.o main.o main_loop.o regex.o signal.o
                    cc $ldflags -o ed buffer.o carg_parser.o global.o io.o main.o main_loop.o regex.o signal.o "$du_lib"
                )
                if [[ "$configure_only" -eq 0 ]]; then
                    cp "$pdir/build/ed" "$out_bin/ed"
                    build_native_exec_wrapper "$out_bin" red /bin/ed -r
                fi
                ;;
            m4)
                (
                    cd "$pdir/build"
                    env "${p1_cfg_env[@]}" /bin/bash "$psrc/configure" \
                        --build="$target" --host="$target" --prefix=/usr --bindir=/bin \
                        --disable-nls --disable-threads --without-libsigsegv
                    sed -i 's/\(S\["REPLACE_MBSTATE_T"\]=\)"1"/\1"0"/' config.status && ./config.status
                    [[ "$configure_only" -eq 1 ]] && exit 0
                    make "${p1_make_args[@]}" -j "$jobs" -C lib all
                    make "${p1_make_args[@]}" -j "$jobs" -C src m4
                )
                [[ "$configure_only" -eq 0 ]] && cp "$pdir/build/src/m4" "$out_bin/m4"
                ;;
            findutils)
                (
                    cd "$pdir/build"
                    env "${p1_cfg_env[@]}" /bin/bash "$psrc/configure" \
                        --build="$target" --host="$target" --prefix=/usr --bindir=/bin \
                        --disable-nls --disable-threads --without-selinux
                    sed -i 's/\(S\["REPLACE_MBSTATE_T"\]=\)"1"/\1"0"/' config.status && ./config.status
                    [[ "$configure_only" -eq 1 ]] && exit 0
                    make "${p1_make_args[@]}" -j "$jobs" -C gl/lib all
                    make "${p1_make_args[@]}" -j "$jobs" -C lib all
                    make "${p1_make_args[@]}" -j "$jobs" -C find find
                    make "${p1_make_args[@]}" -j "$jobs" -C xargs xargs
                )
                if [[ "$configure_only" -eq 0 ]]; then
                    cp "$pdir/build/find/find" "$out_bin/find"
                    cp "$pdir/build/xargs/xargs" "$out_bin/xargs"
                fi
                ;;
            tar)
                (
                    cd "$pdir/build"
                    env "${p1_cfg_env[@]}" DEFAULT_RMT_COMMAND="" /bin/bash "$psrc/configure" \
                        --build="$target" --host="$target" --prefix=/usr --bindir=/bin \
                        --disable-nls --without-selinux --without-posix-acls --without-xattrs
                    sed -i 's/\(S\["REPLACE_MBSTATE_T"\]=\)"1"/\1"0"/' config.status && ./config.status
                    [[ "$configure_only" -eq 1 ]] && exit 0
                    make "${p1_make_args[@]}" -j "$jobs" -C gnu all
                    make "${p1_make_args[@]}" -j "$jobs" -C lib all
                    make "${p1_make_args[@]}" -j "$jobs" -C src tar
                )
                [[ "$configure_only" -eq 0 ]] && cp "$pdir/build/src/tar" "$out_bin/tar"
                ;;
            cpio)
                (
                    cd "$pdir/build"
                    env "${p1_cfg_env[@]}" /bin/bash "$psrc/configure" \
                        --build="$target" --host="$target" --prefix=/usr --bindir=/bin \
                        --disable-nls --disable-mt
                    sed -i 's/\(S\["REPLACE_MBSTATE_T"\]=\)"1"/\1"0"/' config.status && ./config.status
                    [[ "$configure_only" -eq 1 ]] && exit 0
                    make "${p1_make_args[@]}" -j "$jobs" -C gnu all
                    make "${p1_make_args[@]}" -j "$jobs" -C lib all
                    make "${p1_make_args[@]}" -j "$jobs" -C src cpio
                )
                [[ "$configure_only" -eq 0 ]] && cp "$pdir/build/src/cpio" "$out_bin/cpio"
                ;;
            *)
                printf 'Error: unsupported Phase 1 GNU package: %s\n' "$pkg" >&2
                exit 2
                ;;
        esac
    done

    if [[ "$configure_only" -eq 0 ]]; then
        chmod +x "$out_bin"/* 2>/dev/null || true
    fi
}

if [[ "$gnu_utils_only" -eq 0 ]]; then
    printf '=== SaeOS Self-Hosted Dynamic GNU Coreutils (%s) ===\n' "$src_name"
    printf 'Workspace: %s\n' "$build_root"

    (cd "$sdk" && sha256sum -c coreutils-source.sha256)
    printf 'Extracting %s...\n' "$src_name"
    tar -xzf "$sdk/coreutils-source.tar.gz" -C "$build_root"
    # Guest tar writes files in alphabetical order with current timestamps; recreate
    # shipped generated files after a 1s tick so their mtimes are strictly newer than
    # their inputs (e.g. dircolors.h vs dircolors.hin) across recursive sub-makes.
    sleep 1
    for gen in \
        aclocal.m4 configure Makefile.in m4/cu-progs.m4 lib/config.hin \
        lib/parse-datetime.c src/dircolors.h src/fs-is-local.h src/fs.h src/primes.h; do
        p="$build_root/$src_name/$gen"
        if [[ -f "$p" ]]; then
            cp "$p" "$p.tmp" && mv "$p.tmp" "$p"
        fi
    done

    source "$sdk/configure-flags.sh"
    extra_flags=()
    if [[ "$single_binary" -eq 1 ]]; then
        extra_flags+=(--enable-single-binary=symlinks)
    fi

    if [[ "$install_system" -eq 1 ]]; then
        extra_flags+=(--prefix=/usr --bindir=/bin --libexecdir=/usr/libexec)
    elif [[ -n "$install_prefix" ]]; then
        extra_flags+=(--prefix="$install_prefix")
    else
        extra_flags+=(--prefix="$build_root/install")
    fi

    cd "$build_root/build"
    printf 'Configuring GNU Coreutils natively with dynamic guest cc...\n'
    if ! CONFIG_SHELL=/bin/bash \
        CC=cc \
        CFLAGS="-O2" \
        LDFLAGS="$ldflags" \
        LD=/bin/ld.lld \
        AR=ar \
        RANLIB=ranlib \
        HELP2MAN=true \
        MAKEINFO=true \
        gl_cv_func_mbrtowc_incomplete_state=yes \
        gl_cv_func_mbrtowc_sanitycheck=yes \
        gl_cv_func_getcwd_path_max=yes \
        gl_cv_func_nanosleep=yes \
        gl_cv_func_sleep_works=yes \
        /bin/bash "../$src_name/configure" \
            --build="$target" \
            --host="$target" \
            "${coreutils_configure_flags[@]}" \
            "${extra_flags[@]}"; then
        printf 'Native GNU Coreutils configure failed\n' >&2
        if [[ -r config.log ]]; then
            tail -n 80 config.log >&2
        fi
        exit 1
    fi

    sed -i 's/\(S\["REPLACE_MBSTATE_T"\]=\)"1"/\1"0"/' config.status
    ./config.status

    if [[ "$configure_only" -eq 1 && "$with_gnu_utils" -eq 0 ]]; then
        printf 'Configure complete: %s/build\n' "$build_root"
        exit 0
    fi

    make_common_args=(
        -o "../$src_name/configure"
        -o "../$src_name/aclocal.m4"
        -o "../$src_name/Makefile.in"
        -o "../$src_name/m4/cu-progs.m4"
        -o "../$src_name/lib/config.hin"
        -o "../$src_name/lib/parse-datetime.c"
        -o "../$src_name/src/dircolors.h"
        -o "../$src_name/src/fs-is-local.h"
        -o "../$src_name/src/fs.h"
        -o "../$src_name/src/primes.h"
        SHELL=/bin/bash
        SUBDIRS=.
        INFO_DEPS=
        man1_MANS=
        ACLOCAL=true
        AUTOCONF=true
        AUTOHEADER=true
        AUTOMAKE=true
        HELP2MAN=true
        MAKEINFO=true
    )

    if [[ "$configure_only" -eq 0 ]]; then
        printf 'Building dynamically linked GNU Coreutils (-j %s)...\n' "$jobs"
        if ! make "${make_common_args[@]}" -j "$jobs" all; then
            printf 'Native GNU Coreutils make failed\n' >&2
            exit 1
        fi

        if [[ "$do_install" -eq 1 ]]; then
            printf 'Installing GNU Coreutils...\n'
            make "${make_common_args[@]}" install-exec
        fi

        printf '\n=== Dynamic Linking Verification ===\n'
        if [[ "$single_binary" -eq 1 ]]; then
            ldd ./src/coreutils
            LD_DEBUG=statistics ./src/coreutils --coreutils-prog=true
        else
            ldd ./src/ls
            LD_DEBUG=statistics ./src/true
        fi
    fi
fi

if [[ "$with_gnu_utils" -eq 1 ]]; then
    if [[ "$install_system" -eq 1 ]]; then
        p1_out_bin="$build_root/stage/bin"
    elif [[ "$do_install" -eq 1 ]]; then
        p1_out_bin="${install_prefix:-$build_root/install}/bin"
    else
        p1_out_bin="$build_root/gnu-utils/bin"
    fi
    build_phase1_gnu_utils "$p1_out_bin"
fi

if [[ "$configure_only" -eq 1 ]]; then
    printf 'Configure complete: %s\n' "$build_root"
    exit 0
fi

if [[ "$install_system" -eq 1 ]]; then
    if [[ "$gnu_utils_only" -eq 0 ]]; then
        printf '\nStaging GNU Coreutils for system replacement (%s/stage)...\n' "$build_root"
        cd "$build_root/build"
        make "${make_common_args[@]}" DESTDIR="$build_root/stage" install-exec
    fi
    verify_staged_coreutils "$build_root/stage"

    if is_root_uid_gid; then
        apply_system_install "$build_root"
    elif [[ -x /bin/doas ]]; then
        printf '\nElevating via doas to replace /bin utilities as root (uid=0, gid=0)...\n'
        /bin/doas /bin/bash "$script_self" --install-system-only --dir "$build_root"
    else
        printf '\nBuild staged at %s/stage, but /bin/doas is unavailable.\n' "$build_root" >&2
        printf 'Switch to root (uid=0, gid=0) and run:\n' >&2
        printf '  /bin/bash %s --install-system-only --dir %s\n' "$script_self" "$build_root" >&2
        exit 1
    fi
    exit 0
fi

if [[ "$gnu_utils_only" -eq 1 ]]; then
    printf '\nDone! Built dynamic Phase 1 GNU utilities in: %s/gnu-utils/bin\n' "$build_root"
    printf 'Try: export PATH="%s/gnu-utils/bin:$PATH"\n' "$build_root"
else
    printf '\nDone! Built dynamic GNU Coreutils in: %s/build/src\n' "$build_root"
    if [[ "$with_gnu_utils" -eq 1 ]]; then
        printf 'Built dynamic Phase 1 GNU utilities in: %s/gnu-utils/bin\n' "$build_root"
        printf 'Try: export PATH="%s/build/src:%s/gnu-utils/bin:$PATH"\n' "$build_root" "$build_root"
    else
        printf 'Try: export PATH="%s/build/src:$PATH"\n' "$build_root"
    fi
fi
