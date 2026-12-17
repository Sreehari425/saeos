#!/usr/bin/env bash
set -euo pipefail

version=23.1.5
archive_sha=fb50b1eac93ddeb3aa8dab4cfe324dff74f4a9c2bdee6160c9e36188f8d06a6e
archive_name=llvm-project-$version.src.tar.xz
archive_url=https://github.com/llvm/llvm-project/releases/download/llvmorg-$version/$archive_name
port=$(cd -- "$(dirname -- "$0")" && pwd)
sdk=$(realpath "$1")
distfiles=$(realpath -m "$2")
work=$(realpath -m "$3")
jobs=${SAEOS_LLVM_JOBS:-6}
mkdir -p "$distfiles" "$work"
archive=$distfiles/$archive_name
exec 9>"$work/.lock"
flock 9
if [[ ! -f $archive ]]; then
    partial=$(mktemp "$archive.XXXXXX")
    trap 'rm -f -- "$partial"' EXIT
    curl --fail --show-error --silent --location "$archive_url" -o "$partial"
    printf '%s  %s\n' "$archive_sha" "$partial" | sha256sum -c -
    mv -- "$partial" "$archive"
fi
printf '%s  %s\n' "$archive_sha" "$archive" | sha256sum -c -

if [[ ${4:-} == fetch ]]; then
    exit 0
fi
export SAEOS_SDK=$sdk
export SAEOS_CLANG=$(command -v "${SAEOS_CLANG:-clang}")
export SAEOS_CLANGXX=$(command -v "${SAEOS_CLANGXX:-clang++}")
export SAEOS_LLVM_AR=$(command -v "${SAEOS_AR:-llvm-ar}")
export SAEOS_LLVM_RANLIB=$(command -v "${SAEOS_RANLIB:-llvm-ranlib}")
export SAEOS_CLANG_RESOURCE=$("$SAEOS_CLANG" -print-resource-dir)
export SAEOS_LLVM_STAGE=$work/stage

source_key=$(
    printf '%s\n' "$archive_sha" "${4:-native}"
    find "$port" -type f -print0 | sort -z | xargs -0 sha256sum
    "$SAEOS_CLANG" --version
    "$SAEOS_CLANGXX" --version
)
source_key=$(printf '%s\n' "$source_key" | sha256sum | cut -d' ' -f1)
sdk_key=$(
    find "$sdk/include" "$sdk/lib" -type f -print0 | sort -z | xargs -0 sha256sum |
        sha256sum | cut -d' ' -f1
)
src=$work/src
if [[ ! -f $work/source-key || $(<"$work/source-key") != "$source_key" ]]; then
    rm -rf -- "$src" "$work/host" "$work/builtins" "$work/runtimes" "$work/guest" "$SAEOS_LLVM_STAGE"
    rm -f -- "$work/ready"
    mkdir -p "$src"
    tar -xJf "$archive" --strip-components=1 -C "$src"
    for patch in "$port"/*.patch; do
        [[ ! -f $patch ]] || patch -d "$src" -p1 < "$patch"
    done
    printf '%s\n' "$source_key" > "$work/source-key"
fi
if [[ -f $work/ready && $(<"$work/ready") == "$sdk_key" ]]; then
    exit 0
fi
rm -f -- "$work/ready"
if [[ ! -f $work/sdk-key || $(<"$work/sdk-key") != "$sdk_key" ]]; then
    rm -rf -- "$work/builtins" "$work/runtimes" "$work/guest" "$SAEOS_LLVM_STAGE"
    printf '%s\n' "$sdk_key" > "$work/sdk-key"
fi

common=(-G Ninja -DCMAKE_BUILD_TYPE=Release -DLLVM_TARGETS_TO_BUILD=X86
    -DLLVM_INCLUDE_TESTS=OFF -DLLVM_INCLUDE_BENCHMARKS=OFF
    -DLLVM_INCLUDE_EXAMPLES=OFF -DLLVM_INCLUDE_DOCS=OFF
    -DLLVM_ENABLE_ZLIB=OFF -DLLVM_ENABLE_ZSTD=OFF -DLLVM_ENABLE_LIBXML2=OFF
    -DLLVM_ENABLE_CURL=OFF -DLLVM_ENABLE_LIBEDIT=OFF -DLLVM_ENABLE_TERMINFO=OFF)
cross=(-DCMAKE_TOOLCHAIN_FILE="$port/cross.cmake" -DCMAKE_INSTALL_LIBDIR=lib
    -DCMAKE_INSTALL_PREFIX="$SAEOS_LLVM_STAGE" -DLLVM_ENABLE_THREADS=OFF
    -DLLVM_ENABLE_EH=OFF -DLLVM_ENABLE_RTTI=OFF -DLLVM_ENABLE_PLUGINS=OFF
    -DLLVM_ENABLE_UNWIND_TABLES=OFF -DBUILD_SHARED_LIBS=OFF)

if [[ ${4:-} != desktop ]]; then
cmake -S "$src/llvm" -B "$work/host" "${common[@]}" -DLLVM_ENABLE_PROJECTS=clang \
    -DCMAKE_C_COMPILER="${SAEOS_HOST_CC:-$SAEOS_CLANG}" -DCMAKE_CXX_COMPILER="${SAEOS_HOST_CXX:-$SAEOS_CLANGXX}" \
    -DCMAKE_EXE_LINKER_FLAGS="-fuse-ld=lld ${SAEOS_HOST_LDFLAGS:-}"
cmake --build "$work/host" --parallel "$jobs" --target llvm-min-tblgen llvm-tblgen clang-tblgen
fi

cmake -S "$src/compiler-rt/lib/builtins" -B "$work/builtins" "${common[@]}" "${cross[@]}" \
    -DCOMPILER_RT_DEFAULT_TARGET_ONLY=ON -DCOMPILER_RT_INCLUDE_TESTS=OFF
cmake --build "$work/builtins" --parallel "$jobs"
mkdir -p "$SAEOS_LLVM_STAGE/lib/saeos"
builtins=$(find "$work/builtins" -name 'libclang_rt.builtins*.a' -print -quit)
install -m 644 "$builtins" "$SAEOS_LLVM_STAGE/lib/saeos/libclang_rt.builtins.a"

cmake -S "$src/runtimes" -B "$work/runtimes" "${common[@]}" "${cross[@]}" \
    -DLLVM_ENABLE_RUNTIMES='libcxx;libcxxabi' \
    -DLIBCXX_ENABLE_SHARED=OFF -DLIBCXXABI_ENABLE_SHARED=OFF \
    -DLIBCXX_ENABLE_THREADS=ON -DLIBCXXABI_ENABLE_THREADS=ON \
    -DLIBCXX_HAS_PTHREAD_API=ON -DLIBCXXABI_HAS_PTHREAD_API=ON \
    -DLIBCXX_ENABLE_EXCEPTIONS=OFF -DLIBCXXABI_ENABLE_EXCEPTIONS=OFF \
    -DLIBCXX_ENABLE_RTTI=OFF -DLIBCXXABI_USE_LLVM_UNWINDER=OFF \
    -DLIBCXX_ENABLE_LOCALIZATION=ON -DLIBCXX_ENABLE_WIDE_CHARACTERS=ON \
    -DLIBCXX_ENABLE_FILESYSTEM=ON -DLIBCXX_ENABLE_TIME_ZONE_DATABASE=OFF -DLIBCXX_ENABLE_RANDOM_DEVICE=ON \
    -DLIBCXX_EXTRA_SITE_DEFINES='_LIBCPP_PROVIDES_DEFAULT_RUNE_TABLE;_LIBCPP_USING_DEV_RANDOM'
if [[ ${4:-} == desktop ]]; then
    cmake --build "$work/runtimes" --parallel "$jobs" --target install-cxx-headers
    printf '%s\n' "$sdk_key" > "$work/ready"
    exit 0
fi
cmake --build "$work/runtimes" --parallel "$jobs"
cmake --install "$work/runtimes"

SAEOS_LLVM_LINK_PROBES=1 cmake -S "$src/llvm" -B "$work/guest" "${common[@]}" "${cross[@]}" \
    -DLLVM_ENABLE_LIBCXX=ON \
    -DLLVM_ENABLE_PROJECTS='clang;lld' -DLLVM_NATIVE_TOOL_DIR="$work/host/bin" \
    -DCLANG_INCLUDE_TESTS=OFF -DCLANG_ENABLE_ARCMT=OFF -DCLANG_ENABLE_STATIC_ANALYZER=OFF
cmake --build "$work/guest" --parallel "$jobs" --target clang lld llvm-ar clang-resource-headers

mkdir -p "$SAEOS_LLVM_STAGE/bin" "$SAEOS_LLVM_STAGE/lib/clang" "$SAEOS_LLVM_STAGE/share/licenses/llvm"
for tool in clang lld llvm-ar; do
    install -m 755 "$work/guest/bin/$tool" "$SAEOS_LLVM_STAGE/bin/$tool"
done
mv "$SAEOS_LLVM_STAGE/bin/lld" "$SAEOS_LLVM_STAGE/bin/ld.lld"
mv "$SAEOS_LLVM_STAGE/bin/llvm-ar" "$SAEOS_LLVM_STAGE/bin/ar"
cp "$SAEOS_LLVM_STAGE/bin/ar" "$SAEOS_LLVM_STAGE/bin/ranlib"
cp -R "$work/guest/lib/clang/." "$SAEOS_LLVM_STAGE/lib/clang"
for component in llvm clang lld libcxx libcxxabi compiler-rt; do
    install -m 644 "$src/$component/LICENSE.TXT" "$SAEOS_LLVM_STAGE/share/licenses/llvm/$component.txt"
done
for tool in clang ld.lld ar ranlib; do
    ./scripts/check-user-elf.sh "$SAEOS_LLVM_STAGE/bin/$tool"
done
printf '%s\n' "$sdk_key" > "$work/ready"
