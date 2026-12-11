# Native C development and Lua

`make run-dev` boots the BIOS development image. Use `make run-dev-uefi` for
UEFI. The host needs Clang, LLD, LLVM archive tools, CMake, Ninja, GNU Make,
Perl, curl, xz, QEMU, and the project's Rust toolchain. The first host build
downloads and builds the pinned tools. Use `SAEOS_LLVM_JOBS` to limit build
parallelism and `RUN_MEM` to override the default 4 GiB guest memory.

From the guest shell:

```sh
cd /home/sae
curl https://www.lua.org/ftp/lua-5.4.9.tar.gz > lua-5.4.9.tar.gz
sha256sum -c /usr/share/saeos-dev/lua.sha256
tar -xzf lua-5.4.9.tar.gz
cd lua-5.4.9/src
make generic CC=cc AR="ar rcu" RANLIB=ranlib MYCFLAGS="-DLUA_USE_POSIX"
./lua -e 'print("Hello from Lua built inside SaeOS")'
```

Check the result of each command before continuing. The compiler uses the
installed SaeOS SDK and produces static x86-64 executables. The guest builds
`lua`, `luac`, and `liblua.a` in the source tree. The standard libraries use
the C locale and UTC. Shared C modules and Readline are outside this port.
The guest's source tree and build output live in RAM and disappear on reboot.

Lua 5.4.9 is distributed under the [Lua license](https://www.lua.org/license.html).
The checked-in checksum is from the [Lua release archive](https://www.lua.org/ftp/).
LLVM components use the Apache 2.0 license with LLVM exceptions. Their
license files are installed under `/usr/share/licenses/llvm`.
