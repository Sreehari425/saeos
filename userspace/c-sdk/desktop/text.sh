# HarfBuzz's amalgamated source is built without a C++ runtime dependency.
cxx_headers="$root/llvm/stage/include/c++/v1"
if [[ ! -e $cxx_headers/__config_site ]]; then
    echo "SaeOS libc++ headers missing. Build the native toolchain first." >&2
    exit 1
fi
if [[ ! -e build/libharfbuzz.so.0 || src/harfbuzz/src/harfbuzz.cc -nt build/libharfbuzz.so.0 ]]; then
    "$CC" -O2 -std=c++17 -fno-rtti -fno-exceptions -I"$cxx_headers" -DHAVE_FREETYPE -DHAVE_PTHREAD -DHAVE_UNISTD_H -DHAVE_MMAP -DHAVE_SYS_MMAN_H -I"$SAEOS_SYSROOT/usr/include/freetype2" -shared -Wl,-z,defs,-soname,libharfbuzz.so.0 -o build/libharfbuzz.so.0 src/harfbuzz/src/harfbuzz.cc -lfreetype
fi
install -m755 build/libharfbuzz.so.0 sysroot/usr/lib/
ln -sf libharfbuzz.so.0 sysroot/usr/lib/libharfbuzz.so
mkdir -p sysroot/usr/include/harfbuzz
install -m644 src/harfbuzz/src/hb*.h sysroot/usr/include/harfbuzz/
sed -e 's|%prefix%|/usr|;s|%exec_prefix%|/usr|;s|%libdir%|/usr/lib|;s|%includedir%|/usr/include|' \
    -e 's/%VERSION%/10.4.0/;s/%libs_private%//;s/%requires_private%/freetype2/' \
    src/harfbuzz/src/harfbuzz.pc.in >sysroot/usr/lib/pkgconfig/harfbuzz.pc
# Pango only builds C++ sources for DirectWrite. Omit GIO-dependent CLI tools.
meson_port pango -Dc_args=-Wno-error=unused-but-set-global -Dfontconfig=enabled -Dfreetype=enabled -Dcairo=enabled -Dbuild-testsuite=false -Dbuild-examples=false
