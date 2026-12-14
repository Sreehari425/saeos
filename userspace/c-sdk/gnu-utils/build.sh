#!/usr/bin/env bash
# Cross-build Phase 1 GNU utilities as dynamically linked PIEs for SaeOS.
set -euo pipefail

sdk="$(cd -- "$1" && pwd)"
ports="$(cd -- "$2" && pwd)"
shift 2
here="$(cd -- "$(dirname -- "$0")" && pwd)"

src_dir="$ports/gnu-utils"
out="$ports/gnu-utils-bin"
work_root="$ports/gnu-utils-build"
mkdir -p "$out/bin" "$out/licenses" "$work_root"

ALL_PKGS=(diffutils patch gzip gawk which time bc ed m4 findutils tar cpio)
if [[ $# -gt 0 ]]; then
    PKGS=("$@")
else
    PKGS=("${ALL_PKGS[@]}")
fi

if [[ ! -f "$src_dir/gnu-utils-sources.sha256" ]]; then
    echo "missing $src_dir/gnu-utils-sources.sha256 (run make gnu-utils-source first)" >&2
    exit 1
fi

strip_bin="${SAEOS_STRIP:-llvm-strip}"
if ! command -v "$strip_bin" >/dev/null 2>&1; then
    strip_bin="strip"
fi
jobs="${SAEOS_PORT_JOBS:-$(nproc 2>/dev/null || echo 4)}"

# Shared dynamic PIE wrapper around saeos-cc.
cc_wrap="$work_root/saeos-cc-dyn"
cat > "$cc_wrap" <<EOF
#!/usr/bin/env bash
set -euo pipefail
link=true
shared=false
for arg in "\$@"; do
    case "\$arg" in
        -c|-S|-E|-M|-MM|-fsyntax-only|--version|-dump*|-print-*) link=false ;;
        -shared) shared=true ;;
    esac
done
if "\$link" && ! "\$shared"; then
    exec "$sdk/saeos-cc" -pie "\$@"
fi
exec "$sdk/saeos-cc" -fPIC "\$@"
EOF
chmod +x "$cc_wrap"

verify_pie() {
    local bin="$1"
    if ! readelf -l "$bin" | grep -q '/lib/ld-saeos-x86_64.so.1'; then
        echo "ERROR: $bin missing DynaSae interpreter" >&2
        exit 1
    fi
    if ! readelf -d "$bin" | grep -q 'libc.so.1'; then
        echo "ERROR: $bin does not depend on libc.so.1" >&2
        exit 1
    fi
    if [[ "$(readelf -d "$bin" | grep -c '(NEEDED)')" != "1" ]]; then
        echo "ERROR: $bin has unexpected DT_NEEDED entries:" >&2
        readelf -d "$bin" | grep '(NEEDED)' >&2
        exit 1
    fi
}

stage_bin() {
    local src="$1"
    local name="$2"
    cp "$src" "$out/bin/$name"
    "$strip_bin" --strip-unneeded "$out/bin/$name" 2>/dev/null || true
    chmod 755 "$out/bin/$name"
    verify_pie "$out/bin/$name"
}

build_exec_wrapper() {
    local dst_name="$1"
    local target_path="$2"
    local flag="$3"
    local cfile="$work_root/wrap-${dst_name}.c"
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
    "$cc_wrap" -O2 -fPIE "$cfile" -o "$work_root/wrap-${dst_name}"
    stage_bin "$work_root/wrap-${dst_name}" "$dst_name"
}

common_configure_env=(
    CC="$cc_wrap"
    AR="${SAEOS_AR:-llvm-ar}"
    RANLIB="${SAEOS_RANLIB:-llvm-ranlib}"
    CFLAGS="-O2 -std=gnu17 -fPIE"
    LDFLAGS=""
    ac_cv_prog_cc_c23=no
    ac_cv_func_fork_works=yes
    ac_cv_func_vfork_works=no
    ac_cv_func_getpgrp_void=yes
    ac_cv_func_malloc_0_nonnull=yes
    ac_cv_func_realloc_0_nonnull=yes
    ac_cv_func_calloc_0_nonnull=yes
    gl_cv_func_mbrtowc_incomplete_state=yes
    gl_cv_func_mbrtowc_sanitycheck=yes
    gl_cv_func_nanosleep=yes
    gl_cv_func_sleep_works=yes
    gl_cv_func_getcwd_path_max=yes
    gl_cv_func_getcwd_null=yes
    gl_cv_func_getcwd_posix_signature=yes
    gl_cv_func_working_mktime=yes
    gl_cv_func_strcasecmp_works=yes
    fu_cv_sys_mounted_fread=no
    ac_list_mounted_fs=no
    FORCE_UNSAFE_CONFIGURE=1
)

common_make_overrides=(
    INFO_DEPS=
    man1_MANS=
    man_MANS=
    HELP2MAN=true
    MAKEINFO=true
    ACLOCAL=true
    AUTOCONF=true
    AUTOHEADER=true
    AUTOMAKE=true
)

pkg_key() {
    local pkg="$1"
    {
        grep " ${pkg}-source.tar.gz\$" "$src_dir/gnu-utils-sources.sha256"
        sha256sum "$here/build.sh" "$sdk/lib/libc.so.1" "$sdk/include/unistd.h" "$sdk/include/sys/resource.h" "$sdk/include/sys/wait.h"
    } | sha256sum | awk '{print $1}'
}

build_pkg() {
    local pkg="$1"
    local want
    want="$(pkg_key "$pkg")"
    local stamp="$out/.stamp-$pkg"
    if [[ -f "$stamp" && "$(cat "$stamp")" == "$want" ]]; then
        echo "gnu-utils-port: $pkg up to date"
        return 0
    fi

    echo "=== gnu-utils-port: building $pkg ==="
    local pwork="$work_root/$pkg"
    rm -rf "$pwork"
    mkdir -p "$pwork/src" "$pwork/build"
    tar -xzf "$src_dir/${pkg}-source.tar.gz" -C "$pwork/src" --strip-components=1

    unset MAKEFLAGS MFLAGS

    case "$pkg" in
        diffutils)
            (
                cd "$pwork/build"
                env "${common_configure_env[@]}" \
                    "$pwork/src/configure" \
                    --host=x86_64-unknown-saeos \
                    --prefix=/usr --bindir=/bin \
                    --disable-nls --disable-threads
                make -j"$jobs" "${common_make_overrides[@]}" -C lib all
                make -j"$jobs" "${common_make_overrides[@]}" -C src diff cmp diff3 sdiff
            )
            for b in diff cmp diff3 sdiff; do
                stage_bin "$pwork/build/src/$b" "$b"
            done
            ;;

        patch)
            (
                cd "$pwork/build"
                env "${common_configure_env[@]}" \
                    "$pwork/src/configure" \
                    --host=x86_64-unknown-saeos \
                    --prefix=/usr --bindir=/bin \
                    --disable-xattr --disable-threads
                make -j"$jobs" "${common_make_overrides[@]}" -C lib all
                make -j"$jobs" "${common_make_overrides[@]}" -C src patch
            )
            stage_bin "$pwork/build/src/patch" "patch"
            ;;

        gzip)
            (
                cd "$pwork/build"
                env "${common_configure_env[@]}" \
                    "$pwork/src/configure" \
                    --host=x86_64-unknown-saeos \
                    --prefix=/usr --bindir=/bin \
                    --disable-threads
                make -j"$jobs" "${common_make_overrides[@]}" -C lib all
                make "${common_make_overrides[@]}" version.h
                make -j"$jobs" "${common_make_overrides[@]}" gzip
            )
            stage_bin "$pwork/build/gzip" "gzip"
            build_exec_wrapper "gunzip" "/bin/gzip" "-d"
            build_exec_wrapper "zcat" "/bin/gzip" "-dc"
            ;;

        gawk)
            (
                cd "$pwork/build"
                env "${common_configure_env[@]}" \
                    "$pwork/src/configure" \
                    --host=x86_64-unknown-saeos \
                    --prefix=/usr --bindir=/bin \
                    --disable-nls --disable-mpfr --disable-extensions \
                    --without-readline --disable-pma
                make -j"$jobs" "${common_make_overrides[@]}" SUBDIRS="support" all
                make -j"$jobs" "${common_make_overrides[@]}" gawk
            )
            stage_bin "$pwork/build/gawk" "gawk"
            stage_bin "$pwork/build/gawk" "awk"
            ;;

        which)
            (
                cd "$pwork/build"
                env "${common_configure_env[@]}" \
                    "$pwork/src/configure" \
                    --host=x86_64-unknown-saeos \
                    --prefix=/usr --bindir=/bin
                make -j"$jobs" "${common_make_overrides[@]}" which
            )
            stage_bin "$pwork/build/which" "which"
            ;;

        time)
            (
                cd "$pwork/build"
                env "${common_configure_env[@]}" \
                    "$pwork/src/configure" \
                    --host=x86_64-unknown-saeos \
                    --prefix=/usr --bindir=/bin
                make -j"$jobs" "${common_make_overrides[@]}" all
            )
            stage_bin "$pwork/build/src/time" "time"
            ;;

        bc)
            (
                cd "$pwork/build"
                env "${common_configure_env[@]}" \
                    "$pwork/src/configure" \
                    --host=x86_64-unknown-saeos \
                    --prefix=/usr --bindir=/bin \
                    --without-readline --without-libedit
                make -j"$jobs" "${common_make_overrides[@]}" -C lib all
                make -j"$jobs" "${common_make_overrides[@]}" -C bc -o "$pwork/src/bc/libmath.h" bc
                make -j"$jobs" "${common_make_overrides[@]}" -C dc dc
            )
            stage_bin "$pwork/build/bc/bc" "bc"
            stage_bin "$pwork/build/dc/dc" "dc"
            ;;

        ed)
            # ed needs POSIX <regex.h>; reuse gnulib regex.h + libdiffutils.a without
            # exposing gnulib's other wrapper headers.
            if [[ ! -f "$work_root/diffutils/build/lib/libdiffutils.a" ]]; then
                build_pkg diffutils
            fi
            mkdir -p "$pwork/inc"
            {
                echo '#define _REGEX_INCLUDE_LIMITS_H 1'
                echo '#define _REGEX_LARGE_OFFSETS 1'
                echo '#define regcomp rpl_regcomp'
                echo '#define regexec rpl_regexec'
                echo '#define regerror rpl_regerror'
                echo '#define regfree rpl_regfree'
                cat "$work_root/diffutils/src/lib/regex.h"
            } > "$pwork/inc/regex.h"
            (
                cd "$pwork/build"
                "$pwork/src/configure" \
                    --prefix=/usr --bindir=/bin \
                    CC="$cc_wrap" \
                    CPPFLAGS="-I$pwork/inc" \
                    CFLAGS="-O2 -std=gnu17 -fPIE" \
                    LDFLAGS=""
                make -j"$jobs" buffer.o carg_parser.o global.o io.o main.o main_loop.o regex.o signal.o
                "$cc_wrap" -o ed buffer.o carg_parser.o global.o io.o main.o main_loop.o regex.o signal.o \
                    "$work_root/diffutils/build/lib/libdiffutils.a"
            )
            stage_bin "$pwork/build/ed" "ed"
            build_exec_wrapper "red" "/bin/ed" "-r"
            ;;

        m4)
            (
                cd "$pwork/build"
                env "${common_configure_env[@]}" \
                    "$pwork/src/configure" \
                    --host=x86_64-unknown-saeos \
                    --prefix=/usr --bindir=/bin \
                    --disable-nls --disable-threads --without-libsigsegv
                make -j"$jobs" "${common_make_overrides[@]}" -C lib all
                make -j"$jobs" "${common_make_overrides[@]}" -C src m4
            )
            stage_bin "$pwork/build/src/m4" "m4"
            ;;

        findutils)
            (
                cd "$pwork/build"
                env "${common_configure_env[@]}" \
                    "$pwork/src/configure" \
                    --host=x86_64-unknown-saeos \
                    --prefix=/usr --bindir=/bin \
                    --disable-nls --disable-threads --without-selinux
                make -j"$jobs" "${common_make_overrides[@]}" -C gl/lib all
                make -j"$jobs" "${common_make_overrides[@]}" -C lib all
                make -j"$jobs" "${common_make_overrides[@]}" -C find find
                make -j"$jobs" "${common_make_overrides[@]}" -C xargs xargs
            )
            stage_bin "$pwork/build/find/find" "find"
            stage_bin "$pwork/build/xargs/xargs" "xargs"
            ;;

        tar)
            (
                cd "$pwork/build"
                env "${common_configure_env[@]}" \
                    DEFAULT_RMT_COMMAND="" \
                    "$pwork/src/configure" \
                    --host=x86_64-unknown-saeos \
                    --prefix=/usr --bindir=/bin \
                    --disable-nls --without-selinux --without-posix-acls --without-xattrs
                make -j"$jobs" "${common_make_overrides[@]}" -C gnu all
                make -j"$jobs" "${common_make_overrides[@]}" -C lib all
                make -j"$jobs" "${common_make_overrides[@]}" -C src tar
            )
            stage_bin "$pwork/build/src/tar" "tar"
            ;;

        cpio)
            (
                cd "$pwork/build"
                env "${common_configure_env[@]}" \
                    "$pwork/src/configure" \
                    --host=x86_64-unknown-saeos \
                    --prefix=/usr --bindir=/bin \
                    --disable-nls --disable-mt
                make -j"$jobs" "${common_make_overrides[@]}" -C gnu all
                make -j"$jobs" "${common_make_overrides[@]}" -C lib all
                make -j"$jobs" "${common_make_overrides[@]}" -C src cpio
            )
            stage_bin "$pwork/build/src/cpio" "cpio"
            ;;

        *)
            echo "Unknown Phase 1 GNU package: $pkg" >&2
            exit 2
            ;;
    esac

    if [[ -f "$src_dir/licenses/$pkg/COPYING" ]]; then
        mkdir -p "$out/licenses/$pkg"
        install -m 644 "$src_dir/licenses/$pkg/COPYING" "$out/licenses/$pkg/COPYING"
    fi

    printf '%s\n' "$want" > "$stamp"
    echo "=== gnu-utils-port: $pkg OK ==="
}

for pkg in "${PKGS[@]}"; do
    build_pkg "$pkg"
done
