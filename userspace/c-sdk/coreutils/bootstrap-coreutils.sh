#!/bin/bash
# Natively configure and compile dynamically linked GNU Coreutils inside SaeOS.
set -eu

case "$0" in
    /*) script_self="$0" ;;
    */*) script_self="$(cd -- "${0%/*}" && builtin pwd)/${0##*/}" ;;
    *) script_self="$(builtin pwd)/$0" ;;
esac

sdk=/usr/share/saeos-dev/coreutils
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

usage() {
    cat <<'EOF'
Usage: bootstrap-coreutils.sh [OPTIONS]
  --dir DIR                 Build workspace directory (default: ./coreutils-native, or /tmp/coreutils-native if $PWD is read-only)
  --jobs N                  Parallel make jobs (default: 2)
  --single-binary           Build one dynamic coreutils binary with symlinks (--enable-single-binary=symlinks)
  --lazy                    Link utilities with lazy PLT binding (-Wl,-z,lazy)
  --configure-only          Stop after running ./configure
  --install [PREFIX]        Install built utilities to PREFIX (default: <dir>/install)
  --install-system          Build, stage, verify, and replace /bin coreutils (auto-elevates via doas if non-root)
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
}

apply_system_install() {
    local root="$1"
    local stage="$root/stage"

    if ! is_root_uid_gid; then
        printf 'Error: --install-system-only requires root (uid=0, gid=0).\n' >&2
        printf 'Run via doas or use --install-system.\n' >&2
        exit 1
    fi

    printf '=== Stage-2 System Coreutils Replacement (/bin) ===\n'
    printf 'Verifying staged binaries in %s...\n' "$stage"
    verify_staged_coreutils "$stage"

    local s_cp="$stage/bin/cp"
    local s_mv="$stage/bin/mv"
    local s_chmod="$stage/bin/chmod"
    local s_ln="$stage/bin/ln"
    local s_rm="$stage/bin/rm"
    local s_mkdir="$stage/bin/mkdir"
    local s_readlink="$stage/bin/readlink"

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

ldflags="-Wl,--threads=1"
if [[ "$lazy_bind" -eq 1 ]]; then
    ldflags="$ldflags -Wl,-z,lazy"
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
if [[ "${EUID:-1}" -eq 0 ]]; then
    export FORCE_UNSAFE_CONFIGURE=1
fi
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

if [[ "$configure_only" -eq 1 ]]; then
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

if [[ "$install_system" -eq 1 ]]; then
    printf '\nStaging GNU Coreutils for system replacement (%s/stage)...\n' "$build_root"
    make "${make_common_args[@]}" DESTDIR="$build_root/stage" install-exec
    verify_staged_coreutils "$build_root/stage"

    if is_root_uid_gid; then
        apply_system_install "$build_root"
    elif [[ -x /bin/doas ]]; then
        printf '\nElevating via doas to replace /bin coreutils as root (uid=0, gid=0)...\n'
        /bin/doas /bin/bash "$script_self" --install-system-only --dir "$build_root"
    else
        printf '\nBuild staged at %s/stage, but /bin/doas is unavailable.\n' "$build_root" >&2
        printf 'Switch to root (uid=0, gid=0) and run:\n' >&2
        printf '  /bin/bash %s --install-system-only --dir %s\n' "$script_self" "$build_root" >&2
        exit 1
    fi
    exit 0
fi

printf '\nDone! Built dynamic GNU Coreutils in: %s/build/src\n' "$build_root"
printf 'Try: export PATH="%s/build/src:$PATH"\n' "$build_root"
