#!/bin/bash
# Natively fetch, verify, and build Lua 5.4.9 inside SaeOS (dynamic PIE by default, or --static).
set -eu

case "$0" in
    /*) script_self="$0" ;;
    */*) script_self="$(cd -- "${0%/*}" && builtin pwd)/${0##*/}" ;;
    *) script_self="$(builtin pwd)/$0" ;;
esac

export PATH="/bin:/usr/bin:/usr/libexec/saeos-bash"
export LC_ALL=C

lua_ver=5.4.9
archive="lua-$lua_ver.tar.gz"
sha_file=/usr/share/saeos-dev/lua.sha256

url="https://www.lua.org/ftp/$archive"
cacert=/etc/ssl/cert.pem
local_tarball=""
static_build=0
lazy_bind=0
do_install=0
install_system=0
install_system_only=0
install_prefix=""
build_root=""

usage() {
    cat <<'EOF'
Usage: bootstrap-lua.sh [OPTIONS]
  --dir DIR                 Build workspace directory (default: ./lua-native, or /tmp/lua-native if $PWD is read-only)
  --static                  Build static lua/luac + liblua.a (default: dynamic PIE + liblua.so.5.4)
  --lazy                    Link dynamic Lua with lazy PLT binding (-Wl,-z,lazy)
  --url URL                 Source tarball URL (default: https://www.lua.org/ftp/lua-5.4.9.tar.gz)
  --cacert FILE             CA bundle for curl (default: /etc/ssl/cert.pem)
  --tarball FILE            Use a local lua-5.4.9.tar.gz instead of downloading
  --install [PREFIX]        Install built Lua to PREFIX (default: <dir>/install)
  --install-system          Build, stage, verify, and install into /bin (auto-elevates via doas if non-root)
  --install-system-only     Root-only (uid=0, gid=0): apply an already-staged <dir>/stage to / (requires --dir)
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

verify_staged_lua() {
    local stage="$1"
    if [[ ! -x "$stage/bin/lua" || ! -x "$stage/bin/luac" ]]; then
        printf 'Error: staged lua/luac binaries not found in %s/bin\n' "$stage" >&2
        exit 1
    fi

    if [[ -f "$stage/lib/liblua.so.5.4" ]]; then
        local ldd_out
        ldd_out="$(LD_LIBRARY_PATH="$stage/lib" /bin/ldd "$stage/bin/lua")"
        case "$ldd_out" in
            *"liblua.so.5.4"*"/lib/libc.so.1"*|*"/lib/libc.so.1"*"liblua.so.5.4"*) ;;
            *)
                printf 'Error: staged dynamic lua is missing expected shared dependencies:\n%s\n' "$ldd_out" >&2
                exit 1
                ;;
        esac
        LD_LIBRARY_PATH="$stage/lib" "$stage/bin/lua" -v -e 'assert(2 + 2 == 4)'
        LD_LIBRARY_PATH="$stage/lib" "$stage/bin/luac" -v
    else
        "$stage/bin/lua" -v -e 'assert(2 + 2 == 4)'
        "$stage/bin/luac" -v
    fi
}

atomic_install_file() {
    local src="$1"
    local dst_dir="$2"
    local name="$3"
    local executable="$4"
    local tmp="$dst_dir/.${name}.saeos-new"

    mkdir -p "$dst_dir"
    rm -f "$tmp"
    cp "$src" "$tmp"
    if [[ "$executable" -eq 1 ]]; then
        chmod +x "$tmp"
    fi
    mv -f "$tmp" "$dst_dir/$name"
}

apply_system_install() {
    local root="$1"
    local stage="$root/stage"

    if ! is_root_uid_gid; then
        printf 'Error: --install-system-only requires root (uid=0, gid=0).\n' >&2
        printf 'Run via doas or use --install-system.\n' >&2
        exit 1
    fi

    printf '=== System Lua %s Installation ===\n' "$lua_ver"
    printf 'Verifying staged Lua in %s...\n' "$stage"
    verify_staged_lua "$stage"

    local is_dynamic=0
    if [[ -f "$stage/lib/liblua.so.5.4" ]]; then
        is_dynamic=1
        atomic_install_file "$stage/lib/liblua.so.5.4" /lib liblua.so.5.4 1
    fi

    if [[ -f "$stage/usr/lib/liblua.so" ]]; then
        atomic_install_file "$stage/usr/lib/liblua.so" /usr/lib liblua.so 0
    fi
    if [[ -f "$stage/usr/lib/liblua.a" ]]; then
        atomic_install_file "$stage/usr/lib/liblua.a" /usr/lib liblua.a 0
    fi

    for hdr in lua.h luaconf.h lualib.h lauxlib.h lua.hpp; do
        if [[ -f "$stage/usr/include/$hdr" ]]; then
            atomic_install_file "$stage/usr/include/$hdr" /usr/include "$hdr" 0
        fi
    done

    atomic_install_file "$stage/bin/lua" /bin lua 1
    atomic_install_file "$stage/bin/luac" /bin luac 1

    printf '\n=== Live /bin/lua Verification ===\n'
    /bin/lua -v -e 'assert(2 + 2 == 4); print("live lua ok")'
    /bin/luac -v
    if [[ "$is_dynamic" -eq 1 ]]; then
        /bin/ldd /bin/lua
    else
        printf 'Installed static /bin/lua and /bin/luac.\n'
    fi
    printf 'Lua %s system installation complete!\n' "$lua_ver"
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --dir)
            build_root="$2"
            shift 2
            ;;
        --static)
            static_build=1
            shift
            ;;
        --lazy)
            lazy_bind=1
            shift
            ;;
        --url)
            url="$2"
            shift 2
            ;;
        --cacert)
            cacert="$2"
            shift 2
            ;;
        --tarball)
            local_tarball="$2"
            shift 2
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

if [[ "$static_build" -eq 1 && "$lazy_bind" -eq 1 ]]; then
    printf 'Error: --lazy cannot be combined with --static\n' >&2
    exit 2
fi

if [[ "$install_system" -eq 1 && "$do_install" -eq 1 ]]; then
    printf 'Error: --install-system cannot be combined with --install\n' >&2
    exit 2
fi

if [[ -n "$local_tarball" ]]; then
    case "$local_tarball" in
        /*) ;;
        *) local_tarball="$(builtin pwd)/$local_tarball" ;;
    esac
fi

if [[ -z "$build_root" ]]; then
    if [[ "$PWD" == /usr/share/saeos-dev* ]] || [[ ! -w "$PWD" ]]; then
        build_root=/tmp/lua-native
    else
        build_root="$PWD/lua-native"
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

stage="$build_root/stage"
mkdir -p "$build_root" "$stage/bin" "$stage/usr/lib" "$stage/usr/include"

if [[ "$static_build" -eq 1 ]]; then
    mode_label="static"
else
    mode_label="dynamic PIE"
fi

printf '=== SaeOS Self-Hosted Lua %s (%s) ===\n' "$lua_ver" "$mode_label"
printf 'Workspace: %s\n' "$build_root"

if [[ -n "$local_tarball" ]]; then
    printf 'Using local tarball: %s\n' "$local_tarball"
    cp "$local_tarball" "$build_root/$archive"
else
    printf 'Fetching %s...\n' "$url"
    curl --cacert "$cacert" "$url" > "$build_root/$archive"
fi

(cd "$build_root" && sha256sum -c "$sha_file")
printf 'Extracting %s...\n' "$archive"
tar -xzf "$build_root/$archive" -C "$build_root"

src="$build_root/lua-$lua_ver/src"

if [[ "$static_build" -eq 1 ]]; then
    printf 'Building static Lua %s...\n' "$lua_ver"
    (
        cd "$src"
        make generic \
            CC="cc -static" \
            AR="ar rcu" \
            RANLIB=ranlib \
            MYCFLAGS="-DLUA_USE_POSIX" \
            MYLDFLAGS="-Wl,--threads=1"
    )
    cp "$src/lua" "$stage/bin/lua"
    cp "$src/luac" "$stage/bin/luac"
    cp "$src/liblua.a" "$stage/usr/lib/liblua.a"
    chmod +x "$stage/bin/lua" "$stage/bin/luac"
else
    printf 'Building dynamic Lua %s (liblua.so.5.4 + PIE lua/luac)...\n' "$lua_ver"
    mkdir -p "$stage/lib"
    ld_extra="-Wl,--threads=1"
    if [[ "$lazy_bind" -eq 1 ]]; then
        ld_extra="$ld_extra -Wl,-z,lazy"
    fi
    (
        cd "$src"
        printf 'shared: $(ALL_O)\n\tcc -shared %s -Wl,-soname,liblua.so.5.4 -o "%s/lib/liblua.so.5.4" $(BASE_O) -lm -ldl\n' \
            "$ld_extra" "$stage" > shared.mk
        make -f Makefile -f shared.mk shared \
            CC=cc \
            'MYCFLAGS=-fPIC -U__ELF__ -DLUA_USE_POSIX -DLUA_USE_DLOPEN'
    )
    chmod +x "$stage/lib/liblua.so.5.4"
    printf 'INPUT ( /lib/liblua.so.5.4 )\n' > "$stage/usr/lib/liblua.so"

    rpath_flags=()
    if [[ "$install_system" -eq 0 ]]; then
        rpath_flags+=('-Wl,-rpath,$ORIGIN/../lib')
    fi
    cc $ld_extra "${rpath_flags[@]}" -o "$stage/bin/lua" "$src/lua.o" "$stage/lib/liblua.so.5.4" -lm -ldl
    cc $ld_extra "${rpath_flags[@]}" -o "$stage/bin/luac" "$src/luac.o" "$stage/lib/liblua.so.5.4" -lm -ldl
    chmod +x "$stage/bin/lua" "$stage/bin/luac"
fi

for hdr in lua.h luaconf.h lualib.h lauxlib.h lua.hpp; do
    if [[ -f "$src/$hdr" ]]; then
        cp "$src/$hdr" "$stage/usr/include/$hdr"
    fi
done

printf '\n=== Staged Lua Verification ===\n'
verify_staged_lua "$stage"

if [[ "$do_install" -eq 1 ]]; then
    if [[ -z "$install_prefix" ]]; then
        install_prefix="$build_root/install"
    fi
    printf '\nInstalling Lua %s to %s...\n' "$lua_ver" "$install_prefix"
    mkdir -p "$install_prefix/bin" "$install_prefix/lib" "$install_prefix/include"
    cp "$stage/bin/lua" "$install_prefix/bin/lua"
    cp "$stage/bin/luac" "$install_prefix/bin/luac"
    chmod +x "$install_prefix/bin/lua" "$install_prefix/bin/luac"
    if [[ -f "$stage/lib/liblua.so.5.4" ]]; then
        cp "$stage/lib/liblua.so.5.4" "$install_prefix/lib/liblua.so.5.4"
        chmod +x "$install_prefix/lib/liblua.so.5.4"
    fi
    if [[ -f "$stage/usr/lib/liblua.a" ]]; then
        cp "$stage/usr/lib/liblua.a" "$install_prefix/lib/liblua.a"
    fi
    for hdr in lua.h luaconf.h lualib.h lauxlib.h lua.hpp; do
        if [[ -f "$stage/usr/include/$hdr" ]]; then
            cp "$stage/usr/include/$hdr" "$install_prefix/include/$hdr"
        fi
    done
    printf 'Installed Lua %s to %s\n' "$lua_ver" "$install_prefix"
    exit 0
fi

if [[ "$install_system" -eq 1 ]]; then
    if is_root_uid_gid; then
        apply_system_install "$build_root"
    elif [[ -x /bin/doas ]]; then
        printf '\nElevating via doas to install Lua %s into /bin as root (uid=0, gid=0)...\n' "$lua_ver"
        /bin/doas /bin/bash "$script_self" --install-system-only --dir "$build_root"
    else
        printf '\nBuild staged at %s, but /bin/doas is unavailable.\n' "$stage" >&2
        printf 'Switch to root (uid=0, gid=0) and run:\n' >&2
        printf '  /bin/bash %s --install-system-only --dir %s\n' "$script_self" "$build_root" >&2
        exit 1
    fi
    exit 0
fi

printf '\nDone! Built Lua %s (%s) in: %s/bin\n' "$lua_ver" "$mode_label" "$stage"
printf 'Try: %s/bin/lua -v\n' "$stage"
