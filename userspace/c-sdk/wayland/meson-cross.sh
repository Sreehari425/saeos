#!/usr/bin/env bash
# Generate a Meson cross-file for cross-compiling Wayland libraries to SaeOS.
set -euo pipefail
sdk="$(realpath "$1")"
sysroot="$(realpath -m "$2")"
out="$3"
port_dir="$(cd -- "$(dirname -- "$0")" && pwd)"

cat > "$out" <<EOF
[binaries]
c = '$port_dir/saeos-meson-cc'
ar = '${SAEOS_AR:-llvm-ar}'
strip = '${SAEOS_STRIP:-llvm-strip}'
pkg-config = '$port_dir/saeos-pkg-config'
wayland-scanner = '$(command -v wayland-scanner)'

[built-in options]
c_args = ['-O2', '-D_GNU_SOURCE', '-D_DEFAULT_SOURCE', '-Wno-unused-command-line-argument']
c_link_args = ['-L$sysroot/usr/lib', '-Wl,-rpath,/usr/lib']

[properties]
sys_root = '$sysroot'
pkg_config_libdir = '$sysroot/usr/lib/pkgconfig:$sysroot/usr/share/pkgconfig'
needs_exe_wrapper = true

[host_machine]
system = 'saeos'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'
EOF
